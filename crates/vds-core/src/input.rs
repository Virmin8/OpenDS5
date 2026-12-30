// SPDX-License-Identifier: AGPL-3.0-only
//! Button remapping, chords and touchpad shortcuts on USB input reports.

use crate::companion::{REMAP_BUTTONS, Runtime, Settings};
use std::time::{Duration, Instant};
use vds_protocol::persona::HAT_DIRECTIONS;

// Button indexes follow REMAP_BUTTON_IDS in protocol.ts.
const L2: usize = 0;
const DPAD_UP: usize = 3;
const DPAD_LEFT: usize = 4;
const DPAD_DOWN: usize = 5;
const DPAD_RIGHT: usize = 6;
const R2: usize = 8;
const TRIANGLE: usize = 11;
const LFN: usize = 18;
const RFN: usize = 19;
const PS: usize = 20;

const ANALOG_L2: usize = 5;
const ANALOG_R2: usize = 6;
const MUTE_MASK: u8 = 0x04;
/// Touchpad click: Mute stays the mic mute, and holding PS turns it off.
const MODIFIER_MASK: u8 = 0x02;

/// Report byte and mask; the d-pad (mask 0) is hat encoded.
const BUTTONS: [(usize, u8); REMAP_BUTTONS] = [
    (9, 0x04), (9, 0x01), (9, 0x10), (0, 0), (0, 0), (0, 0), (0, 0), (9, 0x40), (9, 0x08),
    (9, 0x02), (9, 0x20), (8, 0x80), (8, 0x40), (8, 0x20), (8, 0x10), (9, 0x80), (10, 0x40),
    (10, 0x80), (10, 0x10), (10, 0x20), (10, 0x01),
];
const DPAD: [(usize, u8); 4] = [(DPAD_UP, 1), (DPAD_RIGHT, 2), (DPAD_DOWN, 4), (DPAD_LEFT, 8)];

const SHORTCUT_REPEAT: Duration = Duration::from_millis(180);
const PS_HOLD: Duration = Duration::from_millis(250);
const PS_REPLAY: Duration = Duration::from_millis(80);

struct Shortcut {
    button: usize,
    event: u8,
    repeat: bool,
    enabled: fn(&Settings) -> bool,
}

const SHORTCUTS: [Shortcut; 5] = [
    Shortcut { button: TRIANGLE, event: 0x03, repeat: false, enabled: |s| s.sleep_keybind_enabled },
    Shortcut { button: DPAD_DOWN, event: 0x01, repeat: true, enabled: |s| s.speaker_volume_shortcut_enabled },
    Shortcut { button: DPAD_UP, event: 0x02, repeat: true, enabled: |s| s.speaker_volume_shortcut_enabled },
    Shortcut { button: DPAD_LEFT, event: 0x06, repeat: false, enabled: |s| s.profile_shortcut_enabled },
    Shortcut { button: DPAD_RIGHT, event: 0x07, repeat: false, enabled: |s| s.profile_shortcut_enabled },
];

/// A lone PS press is held back while a PS chord could still follow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PsGate {
    #[default]
    Idle,
    HeldBack { until: Instant },
    Passing,
    Replaying { until: Instant },
}

/// Per-port state for chords and press-scoped suppression.
#[derive(Clone, Debug, Default)]
pub struct InputState {
    previous: u32,
    consumed: u32,
    modifier_consumed: bool,
    /// When each held shortcut last fired.
    shortcuts: [Option<Instant>; SHORTCUTS.len()],
    ps: PsGate,
}

/// Idle Disconnect activity: buttons, triggers or sticks, but not motion.
pub fn controller_input_active(report: &[u8]) -> bool {
    report.len() >= 11
        && (report[1..5].iter().any(|axis| !(120..=140).contains(axis))
            || report[5..7].iter().any(|trigger| *trigger > 0)
            || report[8] != 0x08
            || report[9] != 0
            || report[10] != 0)
}

fn read_pressed(report: &[u8]) -> u32 {
    let hat = HAT_DIRECTIONS[usize::from((report[8] & 0x0f).min(8))];
    let dpad = DPAD.iter().filter(|(_, bit)| hat & bit != 0).map(|(index, _)| *index);
    let buttons = BUTTONS.iter().enumerate();
    let buttons = buttons.filter(|(_, (byte, mask))| report[*byte] & mask != 0).map(|(i, _)| i);
    dpad.chain(buttons).fold(0, |pressed, index| pressed | 1 << index)
}

fn write_pressed(report: &mut [u8], pressed: u32) {
    let down = |index: usize| pressed & (1 << index) != 0;
    let directions = DPAD.iter().filter(|(index, _)| down(*index)).fold(0, |all, (_, bit)| all | bit);
    // Opposite directions have no hat value and read as neutral.
    let hat = HAT_DIRECTIONS.iter().position(|value| *value == directions).unwrap_or(8);
    report[8] = hat as u8;
    report[9] = 0;
    report[10] &= 0x0e; // keep the touchpad and mute bits
    for (_, (byte, mask)) in BUTTONS.iter().enumerate().filter(|(index, _)| down(*index)) {
        report[*byte] |= mask;
    }
}

impl InputState {
    /// Applies shortcuts, chords and the remap table to a report in place.
    pub fn translate(&mut self, runtime: &mut Runtime, report: &mut [u8], now: Instant) {
        let ps_chords = runtime.chord_bindings.iter().any(|binding| binding.starter == 1);
        let shortcuts = SHORTCUTS.iter().any(|shortcut| (shortcut.enabled)(&runtime.settings));
        let gate_pending = matches!(self.ps, PsGate::HeldBack { .. } | PsGate::Replaying { .. });
        if report.len() < 11
            || (runtime.button_remap.is_none()
                && runtime.chord_bindings.is_empty()
                && !shortcuts
                && !self.modifier_consumed
                && !gate_pending)
        {
            return;
        }

        let mut pressed = read_pressed(report);
        let previous = std::mem::replace(&mut self.previous, pressed);
        let physical_ps = pressed & (1 << PS) != 0;
        self.consumed &= pressed; // released buttons are usable again

        let modifier = report[10] & MODIFIER_MASK != 0;
        self.modifier_consumed &= modifier;
        self.run_shortcuts(runtime, pressed, modifier, now);

        for i in 0..runtime.chord_bindings.len() {
            let binding = runtime.chord_bindings[i];
            let button = 1 << binding.button;
            let starter = match binding.starter {
                1 => pressed & (1 << PS) != 0,
                2 => pressed & (1 << LFN) != 0,
                3 => pressed & (1 << RFN) != 0,
                4 => report[10] & MUTE_MASK != 0,
                _ => false,
            };
            if !starter || pressed & button == 0 {
                continue;
            }
            if previous & button == 0 && self.consumed & button == 0 {
                runtime.queue_event(binding.event);
            }
            self.consumed |= button;
            if binding.starter == 1 {
                self.consumed |= 1 << PS;
            }
        }
        // A PS chord consumes PS until it is released.
        let combo = self.consumed & (1 << PS) != 0;
        pressed &= !self.consumed;
        pressed = self.gate_ps(pressed, physical_ps, combo || !ps_chords, now);

        if let Some(remap) = &runtime.button_remap {
            pressed = apply_remap(remap, pressed, report);
        }
        write_pressed(report, pressed);
        if self.modifier_consumed {
            report[10] &= !MODIFIER_MASK;
        }
    }

    fn run_shortcuts(&mut self, runtime: &mut Runtime, pressed: u32, modifier: bool, now: Instant) {
        for (shortcut, last) in SHORTCUTS.iter().zip(&mut self.shortcuts) {
            let button = 1 << shortcut.button;
            if !((shortcut.enabled)(&runtime.settings) && modifier && pressed & button != 0) {
                *last = None;
                continue;
            }
            self.consumed |= button;
            self.modifier_consumed = true;
            let fire = match last {
                None => true,
                Some(last) => shortcut.repeat && now.duration_since(*last) >= SHORTCUT_REPEAT,
            };
            if fire {
                runtime.queue_event(shortcut.event);
                *last = Some(now);
            }
        }
    }

    fn gate_ps(&mut self, pressed: u32, physical: bool, disabled: bool, now: Instant) -> u32 {
        const BIT: u32 = 1 << PS;
        if disabled {
            self.ps = PsGate::Idle;
            return pressed;
        }
        if physical {
            if matches!(self.ps, PsGate::Idle | PsGate::Replaying { .. }) {
                self.ps = PsGate::HeldBack { until: now + PS_HOLD };
            }
            return match self.ps {
                PsGate::HeldBack { until } if now < until => pressed & !BIT,
                _ => {
                    self.ps = PsGate::Passing;
                    pressed
                }
            };
        }
        // A quick tap with no chord is replayed after its release.
        if matches!(self.ps, PsGate::HeldBack { .. }) {
            self.ps = PsGate::Replaying { until: now + PS_REPLAY };
        }
        match self.ps {
            PsGate::Replaying { until } if now < until => pressed | BIT,
            _ => {
                self.ps = PsGate::Idle;
                pressed
            }
        }
    }
}

fn apply_remap(remap: &[u8; REMAP_BUTTONS], pressed: u32, report: &mut [u8]) -> u32 {
    let (l2, r2) = (report[ANALOG_L2], report[ANALOG_R2]);
    // An unmapped trigger keeps its curve below the digital press threshold.
    let mut analog_l2 = if usize::from(remap[L2]) == L2 { l2 } else { 0 };
    let mut analog_r2 = if usize::from(remap[R2]) == R2 { r2 } else { 0 };
    let mut remapped = 0;
    for source in (0..REMAP_BUTTONS).filter(|source| pressed & (1 << source) != 0) {
        let target = usize::from(remap[source]);
        remapped |= 1 << target;
        // A button mapped to a trigger pulls it fully.
        let value = match source {
            L2 => l2,
            R2 => r2,
            _ => 0xff,
        };
        match target {
            L2 => analog_l2 = analog_l2.max(value),
            R2 => analog_r2 = analog_r2.max(value),
            _ => {}
        }
    }
    report[ANALOG_L2] = analog_l2;
    report[ANALOG_R2] = analog_r2;
    remapped
}
