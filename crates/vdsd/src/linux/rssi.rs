// SPDX-License-Identifier: MIT
//! Signal strength of the connected controllers. The adapter takes about
//! 5 ms to answer, which would delay audio, so a thread does the asking.

use super::check;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(1);

#[link(name = "bluetooth")]
unsafe extern "C" {
    fn hci_get_route(address: *const [u8; 6]) -> c_int;
    fn hci_open_dev(device: c_int) -> c_int;
    fn hci_close_dev(socket: c_int) -> c_int;
    fn hci_read_rssi(socket: c_int, handle: u16, rssi: *mut i8, timeout_ms: c_int) -> c_int;
}

/// `hci_conn_info_req` with room for its one `hci_conn_info`.
#[repr(C)]
#[derive(Default)]
struct ConnectionInfo {
    device: [u8; 6],
    link_type: u8,
    handle: u16,
    info_device: [u8; 6],
    info_type: u8,
    out: u8,
    state: u16,
    link_mode: u32,
}

/// Asks the adapter; `None` when it or the connection is unavailable.
pub fn read(address: &str) -> Option<i8> {
    const HCIGETCONNINFO: libc::Ioctl = 0x8004_48d5;
    const ACL_LINK: u8 = 1;
    let mut device = [0; 6];
    let mut parts = address.split(':');
    for byte in device.iter_mut().rev() {
        *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    // SAFETY: the pointers are valid for the calls, and the socket is closed
    // on every path.
    unsafe {
        let adapter = check(hci_get_route(&device)).ok()?;
        let socket = check(hci_open_dev(adapter)).ok()?;
        let mut info = ConnectionInfo { device, link_type: ACL_LINK, ..Default::default() };
        let mut rssi = 0;
        let request: *mut c_void = (&raw mut info).cast();
        let ok = libc::ioctl(socket, HCIGETCONNINFO, request) == 0
            && hci_read_rssi(socket, info.handle.to_le(), &mut rssi, 200) == 0;
        hci_close_dev(socket);
        ok.then_some(rssi)
    }
}

#[derive(Default)]
struct State {
    addresses: Vec<String>,
    values: HashMap<String, i8>,
    stop: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, read: fn(&str) -> Option<i8>) {
        let mut state = self.lock();
        while !state.stop {
            let addresses = state.addresses.clone();
            drop(state);
            let values =
                addresses.iter().filter_map(|address| Some((address.clone(), read(address)?)));
            let values = values.collect();
            state = self.lock();
            state.values = values;
            let idle = |state: &mut State| !state.stop && state.addresses == addresses;
            // With nobody connected there is nothing to repeat.
            state = if addresses.is_empty() {
                self.wake.wait_while(state, idle).unwrap_or_else(PoisonError::into_inner)
            } else {
                let result = self.wake.wait_timeout_while(state, INTERVAL, idle);
                result.unwrap_or_else(PoisonError::into_inner).0
            };
        }
    }
}

pub struct RssiPoller {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl RssiPoller {
    pub fn new(read: fn(&str) -> Option<i8>) -> Self {
        let shared = Arc::<Shared>::default();
        let thread = std::thread::spawn({
            let shared = shared.clone();
            move || shared.run(read)
        });
        Self { shared, thread: Some(thread) }
    }

    /// The controllers to ask about from now on.
    pub fn watch(&self, addresses: Vec<String>) {
        let mut state = self.shared.lock();
        if state.addresses != addresses {
            state.addresses = addresses;
            self.shared.wake.notify_all();
        }
    }

    /// The last value read, at most about a second old.
    pub fn rssi(&self, address: &str) -> Option<i8> {
        self.shared.lock().values.get(address).copied()
    }
}

impl Drop for RssiPoller {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_info_layout() {
        // sizeof(hci_conn_info_req) is 8, then a 16-byte hci_conn_info.
        assert_eq!(std::mem::offset_of!(ConnectionInfo, handle), 8);
        assert_eq!(size_of::<ConnectionInfo>(), 24);
        assert_eq!(read("00:00:00:00:00:00"), None);
        assert_eq!(read("nonsense"), None);
    }

    #[test]
    fn polls_only_what_is_watched() {
        let poller = RssiPoller::new(|address| (address == "a").then_some(-7));
        assert_eq!(poller.rssi("a"), None);
        let wait = |address: &str| {
            for _ in 0..200 {
                if let Some(value) = poller.rssi(address) {
                    return Some(value);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            None
        };
        poller.watch(vec!["a".into(), "b".into()]);
        assert_eq!(wait("a"), Some(-7));
        assert_eq!(poller.rssi("b"), None);
    }
}
