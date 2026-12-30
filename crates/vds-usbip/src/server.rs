// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
// Copyright (C) 2026 Antonio <bleader93@gmail.com>
//! A USB/IP server for clients on this machine: usbip-win2 on Windows, which
//! has no way to hand a socket to its driver.

use crate::device::Device;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const VERSION: u16 = 0x0111;
const REQ_DEVLIST: u16 = 0x8005;
const REP_DEVLIST: u16 = 0x0005;
const REQ_IMPORT: u16 = 0x8003;
const REP_IMPORT: u16 = 0x0003;
const SPEED_HIGH: u32 = 3;
/// For a client's first message.
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);

/// The name a client imports a port by.
pub fn busid(index: u32) -> String {
    format!("1-{}", index + 1)
}

#[derive(Default)]
struct Link {
    closed: bool,
    /// Set while a client uses the device.
    stream: Option<TcpStream>,
}

struct Export {
    index: u32,
    device: Arc<Device>,
    link: Mutex<Link>,
    changed: Condvar,
    /// Tunes the threads that carry audio.
    tune: fn(),
    /// Called when the client went away by itself.
    on_lost: Box<dyn Fn() + Send + Sync>,
}

type Exports = Arc<Mutex<BTreeMap<u32, Arc<Export>>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs until the process ends.
pub struct Server {
    exports: Exports,
    address: SocketAddr,
}

impl Server {
    pub fn start(address: SocketAddr) -> io::Result<Self> {
        let listener = TcpListener::bind(address)?;
        let address = listener.local_addr()?;
        let exports = Exports::default();
        let shared = exports.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                // One that says nothing must not hold up the others.
                let exports = shared.clone();
                std::thread::spawn(move || serve(client, &exports));
            }
        });
        Ok(Self { exports, address })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Offers `device` until the result is dropped.
    pub fn export(
        &self, index: u32, device: Arc<Device>, tune: fn(), on_lost: Box<dyn Fn() + Send + Sync>,
    ) -> io::Result<Exported> {
        let export = Arc::new(Export {
            index, device, link: Mutex::default(), changed: Condvar::new(), tune, on_lost,
        });
        let mut exports = lock(&self.exports);
        if exports.contains_key(&index) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the virtual port is in use"));
        }
        exports.insert(index, export.clone());
        Ok(Exported { export, exports: self.exports.clone() })
    }
}

pub struct Exported {
    export: Arc<Export>,
    exports: Exports,
}

impl Exported {
    /// Waits for a client to take the device; false after `timeout`.
    pub fn wait_imported(&self, timeout: Duration) -> bool {
        let waiting = |link: &mut Link| link.stream.is_none();
        let wait = self.export.changed.wait_timeout_while(lock(&self.export.link), timeout, waiting);
        wait.unwrap_or_else(PoisonError::into_inner).0.stream.is_some()
    }
}

impl Drop for Exported {
    fn drop(&mut self) {
        lock(&self.exports).remove(&self.export.index);
        let mut link = lock(&self.export.link);
        link.closed = true;
        self.export.device.stop_session();
        if let Some(stream) = &link.stream {
            let _ = stream.shutdown(Shutdown::Both);
        }
        while link.stream.is_some() {
            link = self.export.changed.wait(link).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

fn header(code: u16, status: u32) -> Vec<u8> {
    [&VERSION.to_be_bytes()[..], &code.to_be_bytes(), &status.to_be_bytes()].concat()
}

/// usbip_usb_device
fn describe(export: &Export) -> Vec<u8> {
    let profile = export.device.profile();
    let padded = |text: String, size: usize| {
        let mut bytes = text.into_bytes();
        bytes.resize(size, 0);
        bytes
    };
    let mut bytes = padded(format!("/vds/virtual/dualsense{}", export.index), 256);
    bytes.extend(padded(busid(export.index), 32));
    for word in [1, export.index + 1, SPEED_HIGH] {
        bytes.extend(word.to_be_bytes());
    }
    for id in [profile.vendor_id, profile.product_id, profile.device_version] {
        bytes.extend(id.to_be_bytes());
    }
    bytes.extend(profile.device_class);
    // Configuration 1, the only one.
    bytes.extend([1, 1, profile.interfaces().count() as u8]);
    bytes
}

fn serve(mut client: TcpStream, exports: &Exports) {
    let _ = client.set_read_timeout(Some(HELLO_TIMEOUT));
    let mut hello = [0; 8];
    if client.read_exact(&mut hello).is_err()
        || hello[..2] != VERSION.to_be_bytes()
        || hello[4..] != [0; 4]
    {
        return;
    }
    match u16::from_be_bytes([hello[2], hello[3]]) {
        REQ_DEVLIST => {
            let exports: Vec<_> = lock(exports).values().cloned().collect();
            let mut reply = header(REP_DEVLIST, 0);
            reply.extend((exports.len() as u32).to_be_bytes());
            for export in exports {
                reply.extend(describe(&export));
                for class in export.device.profile().interfaces() {
                    reply.extend(class);
                    reply.push(0);
                }
            }
            let _ = client.write_all(&reply);
        }
        REQ_IMPORT => {
            let mut name = [0; 32];
            if client.read_exact(&mut name).is_err() {
                return;
            }
            let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
            let named = |export: &&Arc<Export>| busid(export.index).as_bytes() == name;
            let export = lock(exports).values().find(named).cloned();
            match export.filter(|export| export.claim(&client)) {
                Some(export) => export.run(client),
                None => {
                    let _ = client.write_all(&header(REP_IMPORT, 1));
                }
            }
        }
        _ => {}
    }
}

impl Export {
    /// False when it is taken already or goes away.
    fn claim(&self, client: &TcpStream) -> bool {
        let Ok(stream) = client.try_clone() else { return false };
        let mut link = lock(&self.link);
        let free = !link.closed && link.stream.is_none();
        if free {
            link.stream = Some(stream);
        }
        free
    }

    fn run(&self, client: TcpStream) {
        let _ = client.set_nodelay(true);
        let _ = client.set_read_timeout(None);
        self.changed.notify_all();
        (self.tune)();
        let reply = [header(REP_IMPORT, 0), describe(self)].concat();
        if (&client).write_all(&reply).is_ok() && !lock(&self.link).closed {
            self.device.run_session(&client, &client, self.tune);
        }
        self.device.reset();
        let closed = {
            let mut link = lock(&self.link);
            link.stream = None;
            link.closed
        };
        self.changed.notify_all();
        if !closed {
            (self.on_lost)();
        }
    }
}
