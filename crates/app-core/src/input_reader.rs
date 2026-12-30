// SPDX-License-Identifier: AGPL-3.0-only
//! What the player presses, read from the kernel's input events (Linux).

use crate::Result;
use crate::modifiers::InputState;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The size of `struct input_event`, whose first 16 bytes are the time.
const EVENT_SIZE: usize = 24;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const ABS_Z: u16 = 2;
const ABS_RZ: u16 = 5;
const ABS_HAT0X: u16 = 16;
const ABS_HAT0Y: u16 = 17;
const TRIGGERS: u64 = 1 << ABS_Z | 1 << ABS_RZ;

fn button(code: u16) -> Option<&'static str> {
    Some(match code {
        0x130 => "cross",
        0x131 => "circle",
        0x133 => "triangle",
        0x134 => "square",
        0x136 => "l1",
        0x137 => "r1",
        0x13a => "create",
        0x13b => "options",
        0x13c => "ps",
        0x13d => "l3",
        0x13e => "r3",
        _ => return None,
    })
}

/// The controller among `/sys/class/input`. Its touchpad, motion sensors and
/// headset jack have the same name, but not both trigger axes and buttons.
pub fn find_node(sys_input: &Path) -> Option<PathBuf> {
    let mut nodes: Vec<_> = fs::read_dir(sys_input).ok()?.flatten().map(|entry| entry.file_name()).collect();
    nodes.sort();
    nodes.into_iter().find(|node| {
        let device = sys_input.join(node).join("device");
        let words = |file: &str| -> Vec<u64> {
            let text = fs::read_to_string(device.join(file)).unwrap_or_default();
            text.split_whitespace().map(|word| u64::from_str_radix(word, 16).unwrap_or(0)).collect()
        };
        node.to_string_lossy().starts_with("event")
            && fs::read_to_string(device.join("name")).is_ok_and(|name| name.to_lowercase().contains("dualsense"))
            && words("capabilities/abs").last().is_some_and(|axes| axes & TRIGGERS == TRIGGERS)
            && words("capabilities/key").iter().any(|keys| *keys != 0)
    }).map(|node| Path::new("/dev/input").join(node))
}

/// Turns the event stream into states.
pub struct Decoder {
    pending: Vec<u8>,
    state: InputState,
}

impl Default for Decoder {
    fn default() -> Self {
        let state = InputState { timestamp_ms: 0.0, l2: 0, r2: 0, lx: 128, ly: 128, buttons: BTreeSet::new() };
        Self { pending: Vec::new(), state }
    }
}

impl Decoder {
    pub fn feed(&mut self, bytes: &[u8], now_ms: f64, mut input: impl FnMut(&InputState)) {
        self.pending.extend_from_slice(bytes);
        let pending = std::mem::take(&mut self.pending);
        let (events, rest) = pending.as_chunks::<EVENT_SIZE>();
        self.pending = rest.to_vec();
        for event in events {
            let kind = u16::from_le_bytes([event[16], event[17]]);
            let code = u16::from_le_bytes([event[18], event[19]]);
            let value = i32::from_le_bytes([event[20], event[21], event[22], event[23]]);
            match kind {
                EV_ABS => self.axis(code, value),
                EV_KEY => if let Some(name) = button(code) { self.press(name, value != 0) },
                EV_SYN => {
                    self.state.timestamp_ms = now_ms;
                    input(&self.state);
                }
                _ => {}
            }
        }
    }

    fn press(&mut self, name: &'static str, pressed: bool) {
        if pressed {
            self.state.buttons.insert(name);
        } else {
            self.state.buttons.remove(name);
        }
    }

    fn axis(&mut self, code: u16, value: i32) {
        let position = value.clamp(0, 255) as u8;
        match code {
            ABS_X => self.state.lx = position,
            ABS_Y => self.state.ly = position,
            ABS_Z => self.state.l2 = position,
            ABS_RZ => self.state.r2 = position,
            ABS_HAT0X => {
                self.press("dpad-left", value < 0);
                self.press("dpad-right", value > 0);
            }
            ABS_HAT0Y => {
                self.press("dpad-up", value < 0);
                self.press("dpad-down", value > 0);
            }
            _ => {}
        }
    }
}

/// Reads until `stopped` (asked a few times a second) or an error, such as
/// the controller going away.
#[cfg(unix)]
pub fn read(stopped: &dyn Fn() -> bool, mut input: impl FnMut(&InputState)) -> Result<()> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    const CHECK_MS: i32 = 200;

    let node = find_node(Path::new("/sys/class/input")).ok_or("No DualSense evdev node found.")?;
    let mut file = fs::File::open(node)?;
    let mut decoder = Decoder::default();
    let mut chunk = [0; EVENT_SIZE * 64];
    while !stopped() {
        let mut poll = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: `poll` is one valid pollfd for the whole call.
        match unsafe { libc::poll(&mut poll, 1, CHECK_MS) } {
            0 => continue,
            -1 => {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }
            _ => {}
        }
        let size = file.read(&mut chunk)?;
        if size == 0 {
            return Err("The controller's input ended.".into());
        }
        decoder.feed(&chunk[..size], crate::time::now_ms() as f64, &mut input);
    }
    Ok(())
}

#[cfg(windows)]
pub fn read(_stopped: &dyn Fn() -> bool, _input: impl FnMut(&InputState)) -> Result<()> {
    Err("No DualSense evdev node found.".into())
}
