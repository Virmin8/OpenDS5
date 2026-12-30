// SPDX-License-Identifier: MIT
//! Keeps the desktop from using the DualSense touchpad as a mouse. Games
//! read touches from the raw HID node, which this leaves alone.

use super::check;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use vds_core::log::{Level, Logger, Scope};

const NAME_SIZE: usize = 256;
/// EVIOCGNAME(NAME_SIZE)
const GET_NAME: libc::Ioctl = 0x8000_4506 | (NAME_SIZE as libc::Ioctl) << 16;
/// EVIOCGRAB
const GRAB: libc::Ioctl = 0x4004_4590;

fn device_name(device: &File) -> Option<String> {
    let mut name = [0u8; NAME_SIZE];
    // SAFETY: the request carries the size of the buffer.
    let size = unsafe { libc::ioctl(device.as_raw_fd(), GET_NAME, name.as_mut_ptr()) };
    let name = &name[..check(size).ok()? as usize];
    Some(String::from_utf8_lossy(name).trim_end_matches('\0').into())
}

/// Grabs every DualSense touchpad; dropping the files releases them.
pub fn grab(logger: &dyn Logger) -> Vec<File> {
    let Ok(nodes) = fs::read_dir("/dev/input") else { return Vec::new() };
    let mut grabbed = Vec::new();
    for node in nodes.flatten().filter(|node| node.file_name().as_bytes().starts_with(b"event")) {
        let path = node.path();
        let device = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path);
        let Ok(device) = device else { continue };
        let Some(name) = device_name(&device) else { continue };
        if !name.contains("DualSense") || !name.contains("Touchpad") {
            continue;
        }
        let path = path.display();
        // SAFETY: EVIOCGRAB takes a plain integer.
        match check(unsafe { libc::ioctl(device.as_raw_fd(), GRAB, 1 as libc::c_int) }) {
            Ok(_) => {
                logger.log(Scope::Companion, Level::Info,
                    &format!("{path} touchpad pointer grabbed ({name})"));
                grabbed.push(device);
            }
            Err(error) => logger.log(Scope::Companion, Level::Warn,
                &format!("{path} touchpad grab failed: {error}")),
        }
    }
    grabbed
}
