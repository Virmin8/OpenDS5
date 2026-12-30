// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! The control pipe. Every client gets a thread, so one that says nothing
//! holds up nobody.

use super::io::{Channel, owned, wide};
use std::io;
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::{Duration, Instant};
use vds_core::{Error, Result};
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_PIPE_BUSY, LocalFree};
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::*;

const TIMEOUT: Duration = Duration::from_secs(1);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CLIENTS: u32 = 16;
const MAX_REQUEST: usize = 8192;
const BUFFER: u32 = 65536;
/// Full access for the system and administrators; signed-in users may talk.
const ACCESS: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;AU)";

fn create(name: &str, first: bool) -> io::Result<Channel> {
    let flags = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let mut descriptor = null_mut();
    // SAFETY: NUL-terminated strings; the descriptor lives until it is freed.
    let pipe = unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(ACCESS).as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe = owned(CreateNamedPipeW(
            wide(name).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | flags,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
            // One more waits for the next client.
            MAX_CLIENTS + 1, BUFFER, BUFFER, 0, &security,
        ));
        LocalFree(descriptor);
        pipe
    };
    Channel::new(pipe?)
}

/// Serves requests on `name` until the process ends.
pub fn serve(name: &str, answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Result<()> {
    let first = create(name, true)
        .map_err(|error| Error(format!("failed to open control pipe {name}: {error}")))?;
    let (name, answer) = (name.to_owned(), Arc::new(answer));
    std::thread::spawn(move || {
        let mut next = Some(first);
        loop {
            // None while there are too many clients.
            let Some(mut client) = next.take().or_else(|| create(&name, false).ok()) else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            if client.accept().is_err() {
                continue;
            }
            // Before this client is served, so that others always find a pipe.
            next = create(&name, false).ok();
            let answer = answer.clone();
            std::thread::spawn(move || {
                let mut request = vec![0; MAX_REQUEST];
                let Ok(size) = client.read(&mut request, None, Some(TIMEOUT)) else { return };
                let request = String::from_utf8_lossy(&request[..size]);
                if let Some(reply) = answer(request.trim_end()) {
                    // Closing leaves the reply for the client to read.
                    let _ = client.write(reply.as_bytes(), None, Some(TIMEOUT));
                }
            });
        }
    });
    Ok(())
}

/// vdsctl's side: sends one request and returns the reply.
pub fn request(name: &str, request: &str) -> Result<String> {
    let mut reply = vec![0u8; BUFFER as usize];
    let mut size = 0;
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        // SAFETY: a NUL-terminated name and buffers of the sizes passed.
        let done = unsafe {
            CallNamedPipeW(
                wide(name).as_ptr(), request.as_ptr().cast(), request.len() as u32,
                reply.as_mut_ptr().cast(), reply.len() as u32, &mut size,
                CONNECT_TIMEOUT.as_millis() as u32,
            )
        };
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            _ if done != 0 => break,
            Some(ERROR_MORE_DATA) => break,
            // Another client was faster.
            Some(ERROR_PIPE_BUSY) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => return Err(Error(format!("failed to connect {name}: {error}"))),
        }
    }
    Ok(String::from_utf8_lossy(&reply[..size as usize]).into_owned())
}
