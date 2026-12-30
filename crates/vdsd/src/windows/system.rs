// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! What the main loop needs from Windows, usbip-win2 and HidHide.

use super::daemon::{Found, LinkEvents, System};
use super::tool::{HIDHIDE, USBIP};
use super::{hid, parse};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use vds_core::bridge::Bluetooth;
use vds_core::log::{Level, Logger, Scope};
use vds_core::{Error, Result};
use vds_usbip::device::Device;
use vds_usbip::server::{Exported, Server, busid};
use windows_sys::Win32::System::Threading::*;
use windows_sys::w;

/// The standard port, which `usbip.exe` uses by itself.
const ADDRESS: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 3240);
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
const ATTACH_POLL: Duration = Duration::from_millis(50);
/// Reports that games ask for first: pairing info, firmware, calibration.
const WANTED_FEATURES: [u8; 3] = [0x09, 0x20, 0x05];

/// Puts the calling thread before everything that is not real-time audio.
/// Late audio is audible at once.
pub fn prioritize() {
    // SAFETY: the current thread and a constant string. The registration ends
    // with the thread.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut 0);
    }
}

pub struct Windows {
    server: Server,
    logger: Arc<dyn Logger>,
}

/// A physical controller that games cannot see.
struct Hidden {
    instance: String,
    /// Whether this daemon hid it, rather than the user.
    added: bool,
    logger: Arc<dyn Logger>,
}

/// Lets this program see hidden devices.
fn register() -> Result<()> {
    let path = std::env::current_exe().map_err(|error| Error(format!("own path unknown: {error}")))?;
    let path = path.to_string_lossy().into_owned();
    HIDHIDE.run(&["--app-reg", &path])?;
    if parse::hidhide_lists(&HIDHIDE.run(&["--app-list"])?, "--app-reg", &path) {
        return Ok(());
    }
    Err(Error("HidHide did not register the vdsd executable".into()))
}

impl Hidden {
    fn new(instance: &str, logger: Arc<dyn Logger>) -> Result<Self> {
        register()?;
        let listed = parse::hidhide_lists(&HIDHIDE.run(&["--dev-list"])?, "--dev-hide", instance);
        if !listed {
            HIDHIDE.run(&["--dev-hide", instance])?;
        }
        // From here on, failing reveals it again.
        let hidden = Self { instance: instance.into(), added: !listed, logger };
        HIDHIDE.run(&["--cloak-on"])?;
        let what = if listed { "kept concealed" } else { "concealed" };
        hidden.logger.log(Scope::Bluetooth, Level::Info,
            &format!("HidHide {what} Bluetooth HID device instance={instance}"));
        Ok(hidden)
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        if !self.added {
            return;
        }
        let instance = &self.instance;
        let (level, text) = match HIDHIDE.run(&["--dev-unhide", instance]) {
            Ok(_) => (Level::Info, format!("HidHide revealed Bluetooth HID device instance={instance}")),
            Err(error) => {
                (Level::Warn, format!("failed to reveal HidHide device instance={instance}: {error}"))
            }
        };
        self.logger.log(Scope::Bluetooth, level, &text);
    }
}

/// The link closes before the controller is revealed.
pub struct HiddenLink {
    link: hid::Link,
    _hidden: Hidden,
}

impl Bluetooth for HiddenLink {
    fn try_send(&mut self, report: &[u8]) -> Result<bool> {
        self.link.try_send(report)
    }
    fn get_feature(&mut self, id: u8) -> Result<Option<Vec<u8>>> {
        self.link.get_feature(id)
    }
    fn set_feature(&mut self, report: &[u8]) -> Result<()> {
        self.link.set_feature(report)
    }
}

/// A virtual controller that is plugged in.
pub struct Plug {
    busid: String,
    logger: Arc<dyn Logger>,
    _exported: Exported,
}

impl Plug {
    fn detach(&self) -> Result<()> {
        if let Some(port) = parse::usbip_port(&USBIP.run(&["port"])?, &self.busid) {
            USBIP.run(&["detach", "-p", &port.to_string()])?;
        }
        Ok(())
    }
}

impl Drop for Plug {
    fn drop(&mut self) {
        let (level, text) = match self.detach() {
            Ok(()) => (Level::Info, format!("USB/IP client detached busid={}", self.busid)),
            Err(error) => (Level::Warn, format!("failed to detach USB/IP client busid={}: {error}", self.busid)),
        };
        self.logger.log(Scope::Usb, level, &text);
    }
}

impl Windows {
    /// Checks that everything the daemon needs is installed.
    pub fn new(logger: Arc<dyn Logger>) -> Result<Self> {
        for (tool, scope, text) in [
            (USBIP, Scope::Port, "usbip-win2 is not installed or usbip.exe is unavailable"),
            (HIDHIDE, Scope::Bluetooth, "HidHide is not installed or HidHideCLI.exe is unavailable"),
        ] {
            if !tool.available() {
                logger.log(scope, Level::Error, text);
                return Err(Error(text.into()));
            }
        }
        register()?;
        let server = Server::start(ADDRESS)
            .map_err(|error| Error(format!("the USB/IP server cannot use {ADDRESS}: {error}")))?;
        Ok(Self { server, logger })
    }
}

impl System for Windows {
    type Link = HiddenLink;
    type Plug = Plug;

    fn open(&self, found: &Found, events: Arc<dyn LinkEvents>) -> Result<(HiddenLink, Vec<Vec<u8>>)> {
        let hidden = Hidden::new(&found.instance, self.logger.clone())?;
        let (link, features) = hid::Link::open(&found.path, &WANTED_FEATURES, events, self.logger.clone())?;
        Ok((HiddenLink { link, _hidden: hidden }, features))
    }

    fn plug(&self, port: u32, usb: Arc<Device>, on_lost: Box<dyn Fn() + Send + Sync>) -> Result<Plug> {
        let exported = self.server.export(port, usb, prioritize, on_lost)
            .map_err(|error| Error(format!("virtual port {port} unavailable: {error}")))?;
        let busid = busid(port);
        let mut client = USBIP.start(&["attach", "-r", "127.0.0.1", "-b", &busid, "--once"], false)?;
        let deadline = Instant::now() + ATTACH_TIMEOUT;
        while !exported.wait_imported(ATTACH_POLL) {
            if let Some(status) = USBIP.poll(&mut client)? {
                USBIP.check(status)?;
            }
            if Instant::now() >= deadline {
                let _ = client.kill();
                return Err(Error(format!("usbip.exe attach timed out for busid={busid}")));
            }
        }
        self.logger.log(Scope::Usb, Level::Info, &format!("USB/IP virtual port attached busid={busid}"));
        Ok(Plug { busid, logger: self.logger.clone(), _exported: exported })
    }

    fn disconnect(&self, address: &str) -> Result<bool> {
        hid::disconnect(address)
    }
}
