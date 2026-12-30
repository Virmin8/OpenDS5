// SPDX-License-Identifier: MIT
//! A virtual USB controller, speaking USB/IP to the host's USB stack.

pub mod device;
mod ds5_usb;
pub mod model;
mod persona_usb;
pub mod profile;
pub mod server;
#[cfg(target_os = "linux")]
pub mod vhci;
