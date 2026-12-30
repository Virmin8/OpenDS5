// SPDX-License-Identifier: MIT
//! A virtual port on the kernel's vhci_hcd driver. Connecting hands one end
//! of a socket pair to vhci_hcd; nothing listens on the network.

use crate::device::Device;
use crate::model::FrameSink;
use crate::profile::Profile;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use vds_core::bridge::Usb;
use vds_core::log::{Level, Logger, Scope};
use vds_core::{Error, Result};
use vds_protocol::frame::{FrameType, MAX_PAYLOAD};

const VHCI: &str = "/sys/devices/platform/vhci_hcd.0";
/// VDEV_ST_NULL: the port is free.
const PORT_FREE: u32 = 4;
const SPEED_HIGH: u32 = 3;
const REATTACH_DELAY: Duration = Duration::from_secs(1);
static FRAME_BUFFER: libc::c_int = 1 << 20;

fn attribute(name: &str) -> std::path::PathBuf {
    Path::new(VHCI).join(name)
}

/// Loads vhci_hcd when needed.
pub fn available() -> Result<()> {
    if !Path::new(VHCI).exists() {
        let _ = std::process::Command::new("modprobe").args(["-q", "vhci-hcd"]).status();
    }
    if attribute("attach").exists() {
        Ok(())
    } else {
        Err(Error("vhci_hcd is not loaded (modprobe vhci-hcd)".into()))
    }
}

struct PortRow {
    port: u32,
    status: u32,
    devid: u32,
}

/// The high-speed rows of vhci_hcd's status table:
/// `hs  0000 004 000 00000000 000000 0-0`
fn parse_status(text: &str) -> Vec<PortRow> {
    let row = |line: &str| {
        let mut fields = line.split_whitespace();
        (fields.next()? == "hs").then_some(())?;
        let port = fields.next()?.parse().ok()?;
        let status = fields.next()?.parse().ok()?;
        let devid = u32::from_str_radix(fields.nth(1)?, 16).ok()?;
        Some(PortRow { port, status, devid })
    };
    text.lines().filter_map(row).collect()
}

fn ports() -> Result<Vec<PortRow>> {
    let path = attribute("status");
    let text = fs::read_to_string(&path)
        .map_err(|error| Error(format!("cannot read {}: {error}", path.display())))?;
    Ok(parse_status(&text))
}

fn first_free_port() -> Result<Option<u32>> {
    Ok(ports()?.iter().find(|row| row.status == PORT_FREE).map(|row| row.port))
}

/// Bus number of the USB 2.0 root hub.
fn high_speed_bus() -> Option<u32> {
    fs::read_dir(VHCI).ok()?.flatten().find_map(|entry| {
        let bus = entry.file_name().to_str()?.strip_prefix("usb")?.parse().ok()?;
        let speed = fs::read_to_string(entry.path().join("speed")).ok()?;
        (speed.trim() == "480").then_some(bus)
    })
}

/// sysfs takes a value in a single write.
fn write_attribute(name: &str, text: &str) -> io::Result<()> {
    let written = OpenOptions::new().write(true).open(attribute(name))?.write(text.as_bytes())?;
    if written == text.len() { Ok(()) } else { Err(io::ErrorKind::WriteZero.into()) }
}

/// For kernels that refuse a UNIX socket. The device's end keeps the
/// UnixStream type: reads, writes and shutdown are the same calls.
fn tcp_pair() -> io::Result<(OwnedFd, UnixStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = TcpStream::connect(listener.local_addr()?)?;
    // Someone else on this machine could have connected first.
    let server = loop {
        let (server, peer) = listener.accept()?;
        if peer == client.local_addr()? {
            break server;
        }
    };
    client.set_nodelay(true)?;
    server.set_nodelay(true)?;
    Ok((client.into(), OwnedFd::from(server).into()))
}

fn unix_pair() -> io::Result<(OwnedFd, UnixStream)> {
    let (kernel, ours) = UnixStream::pair()?;
    Ok((kernel.into(), ours))
}

/// Tighter timers and a head start over ordinary desktop load, without going
/// realtime.
fn tune_pacer() {
    // SAFETY: plain system calls on this thread; failures are harmless.
    unsafe {
        libc::prctl(libc::PR_SET_TIMERSLACK, 50_000 as libc::c_ulong);
        libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, -10);
    }
}

/// Frames to vdsd: `type (u16 le), payload` datagrams, dropped when full.
struct FrameSocket(UnixDatagram);

impl FrameSink for FrameSocket {
    fn frame(&self, kind: FrameType, payload: &[u8]) -> bool {
        if payload.len() > MAX_PAYLOAD {
            return false;
        }
        let bytes = [&(kind as u16).to_le_bytes(), payload].concat();
        self.0.send(&bytes).is_ok()
    }
}

struct Attachment {
    port: u32,
    devid: u32,
    sysfs_marker: String,
    stream: UnixStream,
}

impl Attachment {
    /// Unplugs, unless something else has taken the port since.
    fn detach(&self) {
        let ours = |row: &PortRow| {
            row.port == self.port && row.status != PORT_FREE && row.devid == self.devid
        };
        if ports().is_ok_and(|ports| ports.iter().any(ours)) {
            let _ = write_attribute("detach", &self.port.to_string());
        }
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[derive(Default)]
struct Link {
    wanted: bool,
    attachment: Option<Arc<Attachment>>,
}

struct Shared {
    index: u32,
    label: String,
    logger: Arc<dyn Logger>,
    device: Device,
    link: Mutex<Link>,
    unplugged: Condvar,
}

pub struct VhciPort {
    shared: Arc<Shared>,
    frames: UnixDatagram,
    session: Option<JoinHandle<()>>,
}

impl VhciPort {
    pub fn new(index: u32, logger: Arc<dyn Logger>) -> Result<Self> {
        let label = format!("usbip port {index}");
        let fail = |error: io::Error| Error(format!("frame socket for {label}: {error}"));
        let (frames, sink) = UnixDatagram::pair().map_err(fail)?;
        for socket in [&frames, &sink] {
            socket.set_nonblocking(true).map_err(fail)?;
        }
        // SAFETY: a valid socket and an int of the size passed. Best effort.
        unsafe {
            libc::setsockopt(
                sink.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF,
                (&raw const FRAME_BUFFER).cast(), size_of_val(&FRAME_BUFFER) as libc::socklen_t,
            );
        }
        let device = Device::new(Box::new(FrameSocket(sink)), logger.clone(), label.clone());
        let shared = Shared {
            index, label, logger, device, link: Default::default(), unplugged: Condvar::new(),
        };
        Ok(Self { shared: Arc::new(shared), frames, session: None })
    }

    /// Readable when [`Self::next_frame`] has something.
    pub fn frames_fd(&self) -> BorrowedFd<'_> {
        self.frames.as_fd()
    }

    /// The next frame from the host, into `buffer` (`MAX_PAYLOAD + 2` bytes).
    pub fn next_frame<'a>(&self, buffer: &'a mut [u8]) -> Option<(FrameType, &'a [u8])> {
        let size = self.frames.recv(buffer).ok()?;
        let (kind, payload) = buffer[..size].split_first_chunk()?;
        Some((FrameType::from_value(u16::from_le_bytes(*kind))?, payload))
    }

    pub fn set_profile(&self, profile: &'static Profile) -> Result<()> {
        if self.connected() || !self.shared.device.set_profile(profile) {
            return Err(Error(format!("{} set profile while connected", self.shared.label)));
        }
        Ok(())
    }

    pub fn connected(&self) -> bool {
        self.session.is_some()
    }

    /// Part of the device's sysfs path (`/vhci_hcd.0/usbB/B-P/`), to find its
    /// hidraw node; `None` while unplugged.
    pub fn sysfs_marker(&self) -> Option<String> {
        self.shared.link().attachment.as_ref().map(|attachment| attachment.sysfs_marker.clone())
    }

    /// Plugs the controller in.
    pub fn connect(&mut self) -> Result<()> {
        if self.connected() {
            return Ok(());
        }
        let attachment = self.shared.attach()?;
        *self.shared.link() = Link { wanted: true, attachment: Some(attachment.clone()) };
        let shared = self.shared.clone();
        self.session = Some(std::thread::spawn(move || shared.serve(attachment)));
        Ok(())
    }

    /// Unplugs it; does nothing while unplugged.
    pub fn disconnect(&mut self) {
        let Some(session) = self.session.take() else { return };
        let attachment = std::mem::take(&mut *self.shared.link()).attachment;
        self.shared.unplugged.notify_all();
        if let Some(attachment) = &attachment {
            attachment.detach();
        }
        self.shared.device.stop_session();
        let _ = session.join();
        self.shared.device.reset();
        // Frames of the ended session must not reach the next one.
        while self.frames.recv(&mut [0; 1]).is_ok() {}
        if let Some(attachment) = attachment {
            self.shared.log(Level::Info, &format!("detached from vhci_hcd port={}", attachment.port));
        }
    }
}

impl Usb for VhciPort {
    /// Input, feature replies and mic audio for the host. The device model
    /// has its own queues, so this never reports a full one.
    fn write_frame(&mut self, kind: FrameType, payload: &[u8]) -> Result<bool> {
        self.shared.device.daemon_frame(kind, payload);
        Ok(true)
    }
}

impl Drop for VhciPort {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl Shared {
    fn link(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn log(&self, level: Level, text: &str) {
        self.logger.log(Scope::Usb, level, &format!("{} {text}", self.label));
    }

    fn attach(&self) -> Result<Arc<Attachment>> {
        available()?;
        let bus = high_speed_bus().ok_or(Error("vhci_hcd.0 has no USB 2.0 root hub".into()))?;
        let devid = (1 << 16) | (self.index + 1);
        let mut tcp = false;
        // EBUSY: another USB/IP user took the port first, so try the next one.
        for _ in 0..8 {
            let port = first_free_port()?.ok_or(Error("no free vhci_hcd high-speed port".into()))?;
            let (kernel, stream) = if tcp { tcp_pair() } else { unix_pair() }
                .map_err(|error| Error(format!("USB/IP socket: {error}")))?;
            // vhci_hcd takes its own reference to the socket.
            let request = format!("{port} {} {devid} {SPEED_HIGH}", kernel.as_raw_fd());
            let Err(error) = write_attribute("attach", &request) else {
                let transport = if tcp { "tcp-loopback" } else { "unix" };
                self.log(Level::Info,
                    &format!("attached to vhci_hcd port={port} transport={transport}"));
                let sysfs_marker = format!("/vhci_hcd.0/usb{bus}/{bus}-{}/", port + 1);
                return Ok(Arc::new(Attachment { port, devid, sysfs_marker, stream }));
            };
            match error.raw_os_error() {
                Some(libc::EBUSY) => {}
                Some(libc::EINVAL) if !tcp => {
                    self.log(Level::Info, "vhci_hcd refused a UNIX socket; using loopback TCP");
                    tcp = true;
                }
                _ => return Err(Error(format!("vhci_hcd attach failed port={port}: {error}"))),
            }
        }
        Err(Error("vhci_hcd attach failed: ports kept getting taken".into()))
    }

    /// Runs sessions until unplugged, plugging back in if the host drops the
    /// device (a vhci error, or `usbip detach`).
    fn serve(&self, mut attachment: Arc<Attachment>) {
        loop {
            self.device.run_session(&attachment.stream, &attachment.stream, tune_pacer);
            {
                let mut link = self.link();
                if !link.wanted {
                    return;
                }
                link.attachment = None;
            }
            self.log(Level::Warn, "USB/IP connection lost; re-attaching");
            attachment.detach();
            self.device.reset();
            attachment = loop {
                let wait = self.unplugged.wait_timeout_while(self.link(), REATTACH_DELAY, |link| link.wanted);
                if !wait.unwrap_or_else(PoisonError::into_inner).0.wanted {
                    return;
                }
                match self.attach() {
                    Ok(next) => {
                        let mut link = self.link();
                        if !link.wanted {
                            drop(link);
                            next.detach();
                            return;
                        }
                        link.attachment = Some(next.clone());
                        break next;
                    }
                    Err(error) => self.log(Level::Error, &format!("re-attach failed: {error}")),
                }
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_table() {
        let rows = parse_status(
            "hub port sta spd dev      sockfd local_busid\n\
             hs  0000 006 003 00010001 000009 1-1\n\
             hs  0001 004 000 00000000 000000 0-0\n\
             ss  0008 004 000 00000000 000000 0-0\n",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].port, rows[0].status, rows[0].devid), (0, 6, 0x10001));
        assert_eq!((rows[1].port, rows[1].status), (1, PORT_FREE));
    }

    #[test]
    fn loopback_pair_is_connected() {
        let (kernel, mut ours) = tcp_pair().unwrap();
        ours.write_all(b"hi").unwrap();
        let mut buffer = [0; 2];
        io::Read::read_exact(&mut TcpStream::from(kernel), &mut buffer).unwrap();
        assert_eq!(&buffer, b"hi");
    }
}
