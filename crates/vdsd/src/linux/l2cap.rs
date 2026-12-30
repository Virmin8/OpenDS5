// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! The controller's two Bluetooth L2CAP channels.

use super::{check, not_ready, wait_for};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::time::Duration;
use vds_core::bridge::Bluetooth;
use vds_core::{Error, Result};
use vds_protocol::packet::{
    bt_feature_to_usb_feature_reply, feature_get_packet, feature_set_packet, hidp_output_packet,
};

/// Every error of a [`Link`] starts with this; others are the daemon's own.
pub const LINK_ERROR: &str = "Bluetooth L2CAP";
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
const READ_BUFFER: usize = 1024;
/// The initial feature reports the host asks for first.
const PRIMED_REPORTS: [u8; 3] = [0x09, 0x20, 0x05];
const PRIME_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Control,
    Interrupt,
}

impl Channel {
    pub const BOTH: [Self; 2] = [Self::Control, Self::Interrupt];

    pub fn name(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::Interrupt => "interrupt",
        }
    }

    fn psm(self) -> u16 {
        match self {
            Self::Control => 0x0011,
            Self::Interrupt => 0x0013,
        }
    }
}

/// Where controllers connect to.
pub trait Listener {
    fn fd(&self, channel: Channel) -> BorrowedFd<'_>;
    /// The next waiting channel and the controller's address.
    fn accept(&self, channel: Channel) -> Result<Option<(String, OwnedFd)>>;
}

/// `sockaddr_l2`; numbers are little-endian.
#[repr(C)]
#[derive(Default)]
struct Address {
    family: libc::sa_family_t,
    psm: u16,
    /// Least significant byte first.
    device: [u8; 6],
    cid: u16,
    device_type: u8,
}

pub struct L2capListener([OwnedFd; 2]);

impl L2capListener {
    /// Fails while BlueZ's input plugin holds the HID PSMs.
    pub fn new() -> Result<Self> {
        Ok(Self([listen(Channel::Control)?, listen(Channel::Interrupt)?]))
    }
}

fn listen(channel: Channel) -> Result<OwnedFd> {
    const L2CAP: libc::c_int = 0;
    let psm = channel.psm();
    let open = || {
        let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
        // SAFETY: plain system calls; the new descriptor is owned at once,
        // and the address and option are valid for the sizes passed.
        unsafe {
            let fd = OwnedFd::from_raw_fd(check(libc::socket(libc::AF_BLUETOOTH, kind, L2CAP))?);
            let reuse: libc::c_int = 1;
            check(libc::setsockopt(
                fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_REUSEADDR,
                (&raw const reuse).cast(), size_of_val(&reuse) as libc::socklen_t,
            ))?;
            let address = Address {
                family: libc::AF_BLUETOOTH as libc::sa_family_t,
                psm: psm.to_le(),
                ..Default::default()
            };
            check(libc::bind(
                fd.as_raw_fd(), (&raw const address).cast(),
                size_of::<Address>() as libc::socklen_t,
            ))?;
            check(libc::listen(fd.as_raw_fd(), 1))?;
            Ok(fd)
        }
    };
    open().map_err(|error: io::Error| {
        Error(format!("failed to listen on incoming {LINK_ERROR} PSM {psm:#06x}: {error}"))
    })
}

impl Listener for L2capListener {
    fn fd(&self, channel: Channel) -> BorrowedFd<'_> {
        self.0[channel as usize].as_fd()
    }

    fn accept(&self, channel: Channel) -> Result<Option<(String, OwnedFd)>> {
        let mut peer = Address::default();
        let mut size = size_of::<Address>() as libc::socklen_t;
        // SAFETY: the address buffer is valid for the size passed, and the
        // new descriptor is owned at once.
        let accepted = unsafe {
            check(libc::accept4(
                self.fd(channel).as_raw_fd(), (&raw mut peer).cast(), &mut size,
                libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            ))
            .map(|fd| OwnedFd::from_raw_fd(fd))
        };
        match accepted {
            Ok(fd) => {
                let [a, b, c, d, e, f] = peer.device;
                let address = format!("{f:02x}:{e:02x}:{d:02x}:{c:02x}:{b:02x}:{a:02x}");
                Ok((size as usize >= size_of::<Address>()).then_some((address, fd)))
            }
            Err(error) if not_ready(&error) => Ok(None),
            Err(error) => Err(Error(format!(
                "failed to accept incoming {LINK_ERROR} PSM {:#06x}: {error}", channel.psm()
            ))),
        }
    }
}

/// A connected controller. Closing both channels makes the controller drop
/// the connection.
pub struct Link {
    // Closed in this order.
    interrupt: File,
    control: File,
}

fn fail(what: &str, error: impl std::fmt::Display) -> Error {
    Error(format!("{LINK_ERROR} {what}: {error}"))
}

impl Link {
    /// Both sockets must be non-blocking.
    pub fn new(control: OwnedFd, interrupt: OwnedFd) -> Self {
        Self { interrupt: interrupt.into(), control: control.into() }
    }

    pub fn fd(&self, channel: Channel) -> BorrowedFd<'_> {
        match channel {
            Channel::Control => self.control.as_fd(),
            Channel::Interrupt => self.interrupt.as_fd(),
        }
    }

    /// Writes one packet, waiting up to a second for a busy link.
    fn write(&self, channel: Channel, packet: &[u8]) -> Result<()> {
        let mut file = match channel {
            Channel::Control => &self.control,
            Channel::Interrupt => &self.interrupt,
        };
        loop {
            match file.write(packet) {
                Ok(size) if size == packet.len() => return Ok(()),
                Ok(_) => return Err(fail("write failed", "short packet write")),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    match wait_for(file.as_fd(), libc::POLLOUT, WRITE_TIMEOUT) {
                        Ok(0) => return Err(fail("write failed", "timed out")),
                        Ok(events) if events & libc::POLLOUT != 0 => {}
                        Ok(_) => return Err(fail("write failed", "socket error")),
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(fail("write poll failed", error)),
                    }
                }
                Err(error) => return Err(fail("write failed", error)),
            }
        }
    }

    /// Reads one packet into `buffer`, if there is one.
    fn read<'a>(&self, channel: Channel, buffer: &'a mut [u8]) -> Result<Option<&'a [u8]>> {
        let mut file = match channel {
            Channel::Control => &self.control,
            Channel::Interrupt => &self.interrupt,
        };
        match file.read(buffer) {
            Ok(0) => Err(Error(format!("{LINK_ERROR} {} channel closed", channel.name()))),
            Ok(size) => Ok(Some(&buffer[..size])),
            Err(error) if not_ready(&error) => Ok(None),
            Err(error) => Err(fail(&format!("{} read failed", channel.name()), error)),
        }
    }

    /// Sends a report that must arrive, unlike the paced audio packets.
    pub fn send(&self, report: &[u8]) -> Result<()> {
        self.write(Channel::Interrupt, &hidp_output_packet(report))
    }

    /// The next input or mic packet.
    pub fn read_input(&self) -> Result<Option<Vec<u8>>> {
        let mut buffer = [0; READ_BUFFER];
        Ok(self.read(Channel::Interrupt, &mut buffer)?.map(<[u8]>::to_vec))
    }

    /// The next feature report; other control packets are skipped.
    pub fn read_feature(&self) -> Result<Option<Vec<u8>>> {
        let mut buffer = [0; READ_BUFFER];
        while let Some(packet) = self.read(Channel::Control, &mut buffer)? {
            if let Some(report) = bt_feature_to_usb_feature_reply(packet).filter(|r| !r.is_empty()) {
                return Ok(Some(report.to_vec()));
            }
        }
        Ok(None)
    }

    /// Fetches the feature reports a host reads at once when the controller
    /// appears, handing each one to `store`.
    pub fn prime_features(&mut self, mut store: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        for id in PRIMED_REPORTS {
            self.get_feature(id)?;
            loop {
                let events = match wait_for(self.control.as_fd(), libc::POLLIN, PRIME_TIMEOUT) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => result.map_err(|error| fail("poll failed", error))?,
                };
                if events == 0 {
                    return Err(Error(format!(
                        "timed out waiting for initial Bluetooth feature report {}",
                        vds_core::hex::byte(id)
                    )));
                }
                if events & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    return Err(Error("Bluetooth control channel closed during initial feature \
                                      report fetch".into()));
                }
                let Some(report) = self.read_feature()? else { continue };
                store(&report)?;
                if report[0] == id {
                    break;
                }
            }
        }
        Ok(())
    }
}

impl Bluetooth for Link {
    fn try_send(&mut self, report: &[u8]) -> Result<bool> {
        let packet = hidp_output_packet(report);
        loop {
            match (&self.interrupt).write(&packet) {
                Ok(size) if size == packet.len() => return Ok(true),
                Ok(_) => return Err(fail("write failed", "short packet write")),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) => return Err(fail("write failed", error)),
            }
        }
    }

    /// The answer comes through [`Link::read_feature`].
    fn get_feature(&mut self, id: u8) -> Result<Option<Vec<u8>>> {
        self.write(Channel::Control, &feature_get_packet(id))?;
        Ok(None)
    }

    fn set_feature(&mut self, report: &[u8]) -> Result<()> {
        match feature_set_packet(report) {
            packet if packet.is_empty() => Ok(()),
            packet => self.write(Channel::Control, &packet),
        }
    }
}
