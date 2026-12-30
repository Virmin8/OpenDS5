// SPDX-License-Identifier: AGPL-3.0-only
//! What Windows offers natively: sound, pairing, devices, processes and keys.

pub mod haptics;

#[cfg(windows)]
pub mod devices;
#[cfg(windows)]
pub mod endpoints;
#[cfg(windows)]
pub mod keyboard;
#[cfg(windows)]
pub mod pairing;
#[cfg(windows)]
pub mod pico;
#[cfg(windows)]
pub mod player;
#[cfg(windows)]
pub mod programs;
#[cfg(windows)]
pub mod sessions;
#[cfg(windows)]
mod stream;

/// Lets every thread use COM; the ones of the window already do.
#[cfg(windows)]
fn use_com() {
    static USED: std::sync::Once = std::sync::Once::new();
    USED.call_once(|| {
        // SAFETY: the count is never given back, so COM stays until the end.
        if let Err(error) = unsafe { ::windows::Win32::System::Com::CoIncrementMTAUsage() } {
            log::warn!("COM did not start: {error}");
        }
    });
}

#[cfg(windows)]
fn handle(handle: &impl std::os::windows::io::AsRawHandle) -> ::windows::Win32::Foundation::HANDLE {
    ::windows::Win32::Foundation::HANDLE(handle.as_raw_handle())
}

#[cfg(windows)]
fn owned(handle: ::windows::Win32::Foundation::HANDLE) -> std::os::windows::io::OwnedHandle {
    use std::os::windows::io::FromRawHandle;
    // SAFETY: only called with handles that were just made and have no owner.
    unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle.0) }
}

/// Text up to the first zero.
#[cfg(windows)]
fn text(wide: &[u16]) -> String {
    let end = wide.iter().position(|unit| *unit == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}
