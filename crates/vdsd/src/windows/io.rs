// SPDX-License-Identifier: MIT
//! Reads and writes that can time out or be stopped.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
use windows_sys::Win32::System::Threading::*;

/// `text` as the NUL-terminated UTF-16 that Windows takes.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The text up to the first NUL.
pub fn narrow(text: &[u16]) -> String {
    String::from_utf16_lossy(text.split(|unit| *unit == 0).next().unwrap_or_default())
}

/// A handle just returned by Windows; its error when it is none.
///
/// # Safety
/// `handle` must be new and owned by nobody else.
pub unsafe fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: valid, and owned by nobody else as the caller promises.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// A flag that stays set once it is.
pub struct Event(OwnedHandle);

impl Event {
    pub fn new() -> io::Result<Self> {
        // SAFETY: all arguments may be null; the handle is new.
        unsafe { owned(CreateEventW(null(), 1, 0, null())) }.map(Self)
    }

    pub fn set(&self) {
        // SAFETY: a valid event.
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }
}

/// Opens a device. `access` 0 only allows asking for its properties.
pub fn open(path: &str, access: u32, flags: u32) -> io::Result<OwnedHandle> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    // SAFETY: a NUL-terminated path; the handle is new.
    unsafe {
        owned(CreateFileW(wide(path).as_ptr(), access, share, null(), OPEN_EXISTING, flags, null_mut()))
    }
}

/// A file or pipe opened for overlapped I/O, used for one thing at a time.
pub struct Channel {
    file: OwnedHandle,
    done: Event,
}

impl Channel {
    pub fn new(file: OwnedHandle) -> io::Result<Self> {
        Ok(Self { file, done: Event::new()? })
    }

    pub fn file(&self) -> HANDLE {
        self.file.as_raw_handle()
    }

    /// Fails with `Interrupted` once `stop` is set, and with `TimedOut`.
    pub fn read(
        &mut self, buffer: &mut [u8], stop: Option<&Event>, timeout: Option<Duration>,
    ) -> io::Result<usize> {
        let (data, size) = (buffer.as_mut_ptr(), buffer.len() as u32);
        // SAFETY: `run` returns only when Windows is done with the buffer.
        self.run(stop, timeout, |file, state| unsafe { ReadFile(file, data, size, null_mut(), state) })
    }

    pub fn write(
        &mut self, data: &[u8], stop: Option<&Event>, timeout: Option<Duration>,
    ) -> io::Result<usize> {
        let (data, size) = (data.as_ptr(), data.len() as u32);
        // SAFETY: as in `read`.
        self.run(stop, timeout, |file, state| unsafe { WriteFile(file, data, size, null_mut(), state) })
    }

    /// Waits for a client of this pipe.
    pub fn accept(&mut self) -> io::Result<()> {
        // SAFETY: a valid pipe; `run` outlives the operation.
        match self.run(None, None, |file, state| unsafe { ConnectNamedPipe(file, state) }) {
            Err(error) if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) => Err(error),
            _ => Ok(()),
        }
    }

    /// Never returns while Windows still uses the operation's memory.
    fn run(
        &mut self, stop: Option<&Event>, timeout: Option<Duration>,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        let (file, done) = (self.file.as_raw_handle(), self.done.0.as_raw_handle());
        // SAFETY: all zeros is a valid OVERLAPPED.
        let mut state: OVERLAPPED = unsafe { std::mem::zeroed() };
        state.hEvent = done;
        if start(file, &mut state) == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        let events = [done, stop.map_or(done, |stop| stop.0.as_raw_handle())];
        let ms = timeout.map_or(INFINITE, |timeout| timeout.as_millis() as u32);
        // SAFETY: one or two valid events.
        let waited = unsafe {
            WaitForMultipleObjects(if stop.is_some() { 2 } else { 1 }, events.as_ptr(), 0, ms)
        };
        let failure = match waited {
            WAIT_OBJECT_0 => None,
            WAIT_TIMEOUT => Some(io::ErrorKind::TimedOut.into()),
            WAIT_FAILED => Some(io::Error::last_os_error()),
            _ => Some(io::Error::from(io::ErrorKind::Interrupted)),
        };
        let mut size = 0;
        // SAFETY: the operation started above. A cancelled one is waited for,
        // so that nothing writes to its memory any more.
        let finished = unsafe {
            if failure.is_some() {
                CancelIoEx(file, &state);
            }
            GetOverlappedResult(file, &state, &mut size, 1)
        };
        match failure {
            Some(error) => Err(error),
            None if finished == 0 => Err(io::Error::last_os_error()),
            None => Ok(size as usize),
        }
    }
}
