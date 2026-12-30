// SPDX-License-Identifier: MIT
//! Everything that only exists on Linux.

pub mod bluez;
pub mod clients;
pub mod daemon;
pub mod host_watch;
pub mod l2cap;
pub mod mode;
pub mod rssi;
pub mod sleep;
pub mod system;
pub mod touchpad;

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::time::Duration;

/// Waits for `events` on one descriptor; the events that came, or 0.
fn wait_for(fd: BorrowedFd, events: libc::c_short, timeout: Duration) -> io::Result<libc::c_short> {
    let mut poll = [libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 }];
    poll_all(&mut poll, timeout)?;
    Ok(poll[0].revents)
}

/// poll(2). The timeout is rounded up, so waking means it has passed.
fn poll_all(fds: &mut [libc::pollfd], timeout: Duration) -> io::Result<()> {
    let ms = timeout.as_micros().div_ceil(1000).min(libc::c_int::MAX as u128) as libc::c_int;
    // SAFETY: a valid array of the length passed.
    match unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Turns a system call's -1 into its error.
fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(io::Error::last_os_error()) } else { Ok(result) }
}

/// Whether to come back later rather than give up.
fn not_ready(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}
