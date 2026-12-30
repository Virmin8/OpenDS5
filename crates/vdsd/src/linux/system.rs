// SPDX-License-Identifier: MIT
//! The parts of Linux the daemon uses, replaceable in tests.

use super::l2cap::{L2capListener, Listener};
use super::sleep::SleepWatcher;
use super::{bluez, host_watch, rssi, touchpad};
use std::fs::File;
use std::os::fd::BorrowedFd;
use std::path::PathBuf;
use std::sync::Arc;
use vds_core::Result;
use vds_core::bridge::Usb;
use vds_core::config::ControllerTarget;
use vds_core::log::Logger;
use vds_protocol::frame::FrameType;
use vds_usbip::profile::Profile;
use vds_usbip::vhci::VhciPort;

/// A virtual USB port.
pub trait VirtualUsb: Usb {
    fn frames_fd(&self) -> BorrowedFd<'_>;
    fn next_frame<'a>(&self, buffer: &'a mut [u8]) -> Option<(FrameType, &'a [u8])>;
    /// Only while unplugged.
    fn set_profile(&mut self, profile: &'static Profile) -> Result<()>;
    fn connect(&mut self) -> Result<()>;
    fn disconnect(&mut self);
    /// The host's hidraw node for this controller.
    fn hidraw_node(&self) -> Option<String>;
}

impl VirtualUsb for VhciPort {
    fn frames_fd(&self) -> BorrowedFd<'_> {
        self.frames_fd()
    }
    fn next_frame<'a>(&self, buffer: &'a mut [u8]) -> Option<(FrameType, &'a [u8])> {
        self.next_frame(buffer)
    }
    fn set_profile(&mut self, profile: &'static Profile) -> Result<()> {
        VhciPort::set_profile(self, profile)
    }
    fn connect(&mut self) -> Result<()> {
        self.connect()
    }
    fn disconnect(&mut self) {
        self.disconnect();
    }
    fn hidraw_node(&self) -> Option<String> {
        host_watch::port_hidraw(&self.sysfs_marker()?)
    }
}

pub trait System {
    type Usb: VirtualUsb;
    type Listener: Listener;
    fn open_port(&self, index: u32, logger: Arc<dyn Logger>) -> Result<Self::Usb>;
    fn listen(&self) -> Result<Self::Listener>;
    /// The controller's Bluetooth device ID, from BlueZ.
    fn modalias(&self, address: &str) -> Result<Option<String>>;
    /// Drops a Bluetooth link; false when BlueZ does not know the device.
    fn disconnect(&self, address: &str) -> Result<bool>;
    fn targets(&self) -> Result<Vec<ControllerTarget>>;
    fn hid_device_present(&self, address: &str) -> bool;
    fn input_plugin_enabled(&self) -> bool;
    fn set_input_plugin(&self, enabled: bool) -> Result<()>;
    fn sleep_watcher(&self) -> Result<SleepWatcher>;
    fn grab_touchpads(&self, logger: &dyn Logger) -> Vec<File>;
    /// Runs on its own thread.
    fn rssi(address: &str) -> Option<i8>;
}

pub struct Linux {
    pub bluetooth_override_script: PathBuf,
}

impl System for Linux {
    type Usb = VhciPort;
    type Listener = L2capListener;

    fn open_port(&self, index: u32, logger: Arc<dyn Logger>) -> Result<VhciPort> {
        VhciPort::new(index, logger)
    }
    fn listen(&self) -> Result<L2capListener> {
        L2capListener::new()
    }
    fn modalias(&self, address: &str) -> Result<Option<String>> {
        bluez::modalias(address)
    }
    fn disconnect(&self, address: &str) -> Result<bool> {
        bluez::disconnect(address)
    }
    fn targets(&self) -> Result<Vec<ControllerTarget>> {
        bluez::targets()
    }
    fn hid_device_present(&self, address: &str) -> bool {
        bluez::hid_device_present(address)
    }
    fn input_plugin_enabled(&self) -> bool {
        bluez::input_plugin_enabled().unwrap_or(false)
    }
    fn set_input_plugin(&self, enabled: bool) -> Result<()> {
        bluez::set_input_plugin(&self.bluetooth_override_script, enabled)
    }
    fn sleep_watcher(&self) -> Result<SleepWatcher> {
        SleepWatcher::new()
    }
    fn grab_touchpads(&self, logger: &dyn Logger) -> Vec<File> {
        touchpad::grab(logger)
    }
    fn rssi(address: &str) -> Option<i8> {
        rssi::read(address)
    }
}
