// SPDX-License-Identifier: AGPL-3.0-only
//! Presses keys for the controller's chords.

use crate::Result;
use std::mem::size_of;
use std::thread;
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};

/// Games look at the keyboard once per frame.
const HELD: Duration = Duration::from_millis(20);

/// Keys that share their scan code with the numeric keypad.
fn is_extended(code: u8) -> bool {
    matches!(code, 0x21..=0x28 | 0x2c..=0x2e | 0x5b..=0x5d | 0x90 | 0xad..=0xb3)
}

fn input(code: u8, released: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended(code) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if released {
        flags |= KEYEVENTF_KEYUP;
    }
    // SAFETY: a plain call.
    let scan = unsafe { MapVirtualKeyW(code.into(), MAPVK_VK_TO_VSC) } as u16;
    let key = KEYBDINPUT { wVk: VIRTUAL_KEY(code.into()), wScan: scan, dwFlags: flags, ..Default::default() };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: key } }
}

fn send(inputs: &[INPUT]) -> Result<()> {
    // SAFETY: the inputs have the size passed with them.
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) } as usize;
    if sent == inputs.len() { Ok(()) } else { Err("Windows did not take the keys.".into()) }
}

/// Presses these keys together, then releases them.
pub fn press(codes: &[u8]) -> Result<()> {
    let pressed = send(&codes.iter().map(|code| input(*code, false)).collect::<Vec<_>>());
    thread::sleep(HELD);
    // Also after a failure, so that none stays down.
    let released = send(&codes.iter().rev().map(|code| input(*code, true)).collect::<Vec<_>>());
    pressed.and(released)
}
