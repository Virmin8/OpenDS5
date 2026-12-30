// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! Runs the daemon as a Windows service, or in a console when started there.

use super::daemon::{Daemon, Event};
use super::system::{Windows, prioritize};
use super::{hid, io, pipe};
use crate::options::Options;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering::SeqCst};
use std::sync::mpsc::{Sender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use vds_core::log::{FileLogger, Level, Logger, Scope};
use vds_core::{Error, Result, control};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::Services::*;

const NAME: &str = "vdsd";
const SCAN_INTERVAL: Duration = Duration::from_secs(1);
/// Windows waits this long before it sleeps anyway.
const SLEEP_TIMEOUT: Duration = Duration::from_secs(2);
const STOP_HINT_MS: u32 = 25_000;
const PBT_APMSUSPEND: u32 = 4;

// Windows calls back without any context.
static OPTIONS: OnceLock<Options> = OnceLock::new();
static EVENTS: Mutex<Option<Sender<Event<Windows>>>> = Mutex::new(None);
static STOPPED: AtomicBool = AtomicBool::new(false);
static STATUS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

fn send(event: Event<Windows>) -> bool {
    let events = EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
    events.as_ref().is_some_and(|events| events.send(event).is_ok())
}

/// Also works before the daemon runs.
fn stop() {
    STOPPED.store(true, SeqCst);
    send(Event::Stop);
}

fn report(state: SERVICE_STATUS_CURRENT_STATE, failed: bool) {
    let running = state == SERVICE_RUNNING;
    let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if running {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_POWEREVENT
        } else {
            0
        },
        dwWin32ExitCode: if failed { ERROR_SERVICE_SPECIFIC_ERROR } else { NO_ERROR },
        dwServiceSpecificExitCode: failed.into(),
        dwCheckPoint: pending.into(),
        dwWaitHint: if pending { STOP_HINT_MS } else { 0 },
    };
    let handle = STATUS.load(SeqCst);
    if !handle.is_null() {
        // SAFETY: the handle from registering stays valid.
        unsafe { SetServiceStatus(handle, &status) };
    }
}

unsafe extern "system" fn on_control(
    control: u32, event: u32, _: *mut c_void, _: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report(SERVICE_STOP_PENDING, false);
            stop();
        }
        SERVICE_CONTROL_POWEREVENT if event == PBT_APMSUSPEND => {
            let (sender, done) = sync_channel(1);
            if send(Event::Sleep(sender)) {
                let _ = done.recv_timeout(SLEEP_TIMEOUT);
            }
        }
        SERVICE_CONTROL_POWEREVENT | SERVICE_CONTROL_INTERROGATE => {}
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    }
    NO_ERROR
}

unsafe extern "system" fn service_main(_: u32, _: *mut windows_sys::core::PWSTR) {
    // SAFETY: a NUL-terminated name and a handler without context.
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(io::wide(NAME).as_ptr(), Some(on_control), std::ptr::null())
    };
    STATUS.store(handle, SeqCst);
    report(SERVICE_START_PENDING, false);
    let options = OPTIONS.get().cloned().unwrap_or_default();
    let result = serve(options, || report(SERVICE_RUNNING, false));
    report(SERVICE_STOPPED, result.is_err());
}

unsafe extern "system" fn on_console(kind: u32) -> windows_sys::core::BOOL {
    stop();
    if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
        // Windows ends the process when this returns; main does so before.
        std::thread::sleep(Duration::from_secs(30));
    }
    1
}

pub fn run(options: Options) -> Result<()> {
    let _ = OPTIONS.set(options.clone());
    let mut name = io::wide(NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
    ];
    // SAFETY: a table with the end marker; returns when the service stopped.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } != 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32) {
        return Err(Error(format!("failed to connect service dispatcher: {error}")));
    }
    // SAFETY: a handler that may be called at any time.
    unsafe { SetConsoleCtrlHandler(Some(on_console), 1) };
    serve(options, || {})
}

/// Runs the daemon until it is stopped. `ready` is called once it works.
fn serve(options: Options, ready: impl FnOnce()) -> Result<()> {
    let logger = Arc::new(FileLogger::open(&options.log_path)?);
    let result = serve_logged(options, logger.clone(), ready);
    match &result {
        Ok(()) => logger.log(Scope::Daemon, Level::Info, "Windows daemon stopped"),
        Err(error) => logger.log(Scope::Daemon, Level::Error, &format!("Windows daemon failed: {error}")),
    }
    result
}

fn serve_logged(options: Options, logger: Arc<FileLogger>, ready: impl FnOnce()) -> Result<()> {
    let system = Windows::new(logger.clone())?;
    let mut daemon = Daemon::new(system, options.clone(), logger.clone());
    let events = daemon.sender();
    *EVENTS.lock().unwrap_or_else(PoisonError::into_inner) = Some(events.clone());
    if STOPPED.load(SeqCst) {
        return Ok(());
    }

    let requests = events.clone();
    pipe::serve(&options.socket.to_string_lossy(), move |request| {
        // Asking Windows takes a while, so it happens here.
        let command = control::parse_command(request).map(|(command, _)| command);
        let targets = match command.as_deref() {
            Some("list-targets" | "attach") => hid::known(),
            _ => Ok(Vec::new()),
        };
        let (reply, answer) = sync_channel(1);
        requests.send(Event::Control { request: request.into(), targets, reply }).ok()?;
        answer.recv().ok()
    })?;
    std::thread::spawn(move || {
        while events.send(Event::Found(hid::connected())).is_ok() {
            std::thread::sleep(SCAN_INTERVAL);
        }
    });

    logger.log(Scope::Daemon, Level::Info, "Windows daemon started");
    ready();
    prioritize();
    // SAFETY: plain values; timers are exact to 1 ms until the end.
    unsafe { timeBeginPeriod(1) };
    daemon.run();
    // SAFETY: as above.
    unsafe { timeEndPeriod(1) };
    Ok(())
}
