// SPDX-License-Identifier: MIT
//! Presents the DualSense as a DualShock 4 or Xbox 360 controller.

use crate::{SET_STATE_SIZE, off};

/// Values match the companion SET_HOST_PERSONA command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum HostPersona {
    #[default]
    DualSense = 0,
    Xbox360 = 1,
    Ds4 = 2,
}

pub const SUPPORTED_PERSONA_MASK: u8 = 0x07;

impl HostPersona {
    pub fn from_value(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::DualSense),
            1 => Some(Self::Xbox360),
            2 => Some(Self::Ds4),
            _ => None,
        }
    }
}

/// State carried between reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PersonaState {
    pub ds4_report_counter: u8,
    pub rumble_right: u8,
    pub rumble_left: u8,
}

pub type Ds5OutputReport = [u8; 1 + SET_STATE_SIZE];

/// Hat value to up/right/down/left bits; 8 is neutral.
pub const HAT_DIRECTIONS: [u8; 9] = [0x1, 0x3, 0x2, 0x6, 0x4, 0xc, 0x8, 0x9, 0x0];
const DS5_MIN_REPORT: usize = 54;

fn ds4_touch_point(point: &[u8]) -> [u8; 4] {
    // Same packing as the DualSense; only the touchpad height differs.
    let y = u32::from(point[2] >> 4) | (u32::from(point[3]) << 4);
    let y = ((y * 942 + 540) / 1080).min(941);
    [point[0], point[1], (point[2] & 0x0f) | ((y as u8 & 0x0f) << 4), (y >> 4) as u8]
}

/// Low nibble 0-10 (11 = full on cable), 0x10 = cable.
fn ds4_status(ds5: u8) -> u8 {
    let capacity = (ds5 & 0x0f).min(10);
    match ds5 >> 4 {
        2 => 0x10 | 11,
        1 => 0x10 | capacity,
        _ => capacity,
    }
}

fn ds4_input(input: &[u8], state: &mut PersonaState) -> Vec<u8> {
    let mut out = vec![0; 64];
    out[0] = 0x01;
    out[1..5].copy_from_slice(&input[1..5]);
    // Hat/face and shoulder bytes share the DualShock 4 layout.
    out[5..7].copy_from_slice(&input[8..10]);
    out[7] = ((state.ds4_report_counter & 0x3f) << 2) | (input[10] & 0x03);
    state.ds4_report_counter = state.ds4_report_counter.wrapping_add(1);
    out[8..10].copy_from_slice(&input[5..7]);
    // DualSense timestamps tick every 0.33 us, DualShock 4 every 5.33 us.
    let timestamp = u32::from_le_bytes(input[28..32].try_into().unwrap()) / 16;
    out[10..12].copy_from_slice(&(timestamp as u16).to_le_bytes());
    out[13..25].copy_from_slice(&input[16..28]);
    out[30] = ds4_status(input[53]);
    out[33] = 1;
    out[34] = out[10];
    out[35..39].copy_from_slice(&ds4_touch_point(&input[33..37]));
    out[39..43].copy_from_slice(&ds4_touch_point(&input[37..41]));
    out
}

fn x360_input(input: &[u8]) -> Vec<u8> {
    let (face, shoulder, system) = (input[8], input[9], input[10]);
    let hat = HAT_DIRECTIONS[usize::from((face & 0x0f).min(8))];
    let buttons = [
        (hat, 0x1, 0x0001), (hat, 0x4, 0x0002), (hat, 0x8, 0x0004), (hat, 0x2, 0x0008),
        (face, 0x10, 0x4000), (face, 0x20, 0x1000), (face, 0x40, 0x2000), (face, 0x80, 0x8000),
        (shoulder, 0x01, 0x0100), (shoulder, 0x02, 0x0200), (shoulder, 0x10, 0x0020),
        (shoulder, 0x20, 0x0010), (shoulder, 0x40, 0x0040), (shoulder, 0x80, 0x0080),
        (system, 0x01, 0x0400),
    ]
    .into_iter()
    .filter(|(byte, mask, _)| byte & mask != 0)
    .fold(0u16, |all, (_, _, button)| all | button);

    let mut out = vec![0; 20];
    out[1] = 20;
    out[2..4].copy_from_slice(&buttons.to_le_bytes());
    out[4..6].copy_from_slice(&input[5..7]);
    for (i, value) in input[1..5].iter().enumerate() {
        let axis = i32::from(*value) * 257 - 32768;
        // XInput Y axes point up; the DualSense's point down.
        let axis = if i % 2 == 1 { -axis - 1 } else { axis };
        out[6 + i * 2..8 + i * 2].copy_from_slice(&(axis as i16).to_le_bytes());
    }
    out
}

/// Converts a DualSense USB input report; `None` for the DualSense persona.
pub fn persona_input_report(
    persona: HostPersona, ds5: &[u8], state: &mut PersonaState,
) -> Option<Vec<u8>> {
    if ds5.len() < DS5_MIN_REPORT {
        return None;
    }
    match persona {
        HostPersona::DualSense => None,
        HostPersona::Ds4 => Some(ds4_input(ds5, state)),
        HostPersona::Xbox360 => Some(x360_input(ds5)),
    }
}

fn rumble_report(state: &PersonaState) -> Ds5OutputReport {
    let mut report = [0; 1 + SET_STATE_SIZE];
    report[0] = 0x02;
    report[1 + off::FLAG0] = 0x03;
    report[1 + off::RUMBLE_RIGHT] = state.rumble_right;
    report[2 + off::RUMBLE_RIGHT] = state.rumble_left;
    report[1 + off::FLAG2] = 0x04;
    report
}

/// Converts a persona's output report into a DualSense USB output report.
pub fn persona_output_to_ds5(
    persona: HostPersona, report: &[u8], state: &mut PersonaState,
) -> Option<Ds5OutputReport> {
    match (persona, report) {
        // flags, _, reserved, weak (right), strong (left), R, G, B
        (HostPersona::Ds4, [0x05, flags, _, _, weak, strong, r, g, b, ..]) => {
            if flags & 0x01 != 0 {
                state.rumble_right = *weak;
                state.rumble_left = *strong;
            }
            let mut out = rumble_report(state);
            if flags & 0x02 != 0 {
                out[1 + off::FLAG1] |= 0x04;
                out[1 + off::LED_COLOR..][..3].copy_from_slice(&[*r, *g, *b]);
            }
            Some(out)
        }
        (HostPersona::Xbox360, [0x00, 0x08, _, strong, weak, ..]) => {
            state.rumble_left = *strong;
            state.rumble_right = *weak;
            Some(rumble_report(state))
        }
        // LED patterns: 2-5 flash, 6-9 steady, for players 1-4.
        (HostPersona::Xbox360, [0x01, 0x03, pattern @ 2..=9, ..]) => {
            let mut out = rumble_report(state);
            out[1 + off::FLAG1] |= 0x10;
            out[1 + off::PLAYER_LEDS] = [0x04, 0x0a, 0x15, 0x1b][usize::from((pattern - 2) % 4)];
            Some(out)
        }
        _ => None,
    }
}

/// Builds a DS4 feature reply. Calibration (0x02) and the pairing MAC (0x12)
/// come from the DualSense's own reports 0x05 and 0x09 when available.
pub fn ds4_feature_report(id: u8, requested: usize, calibration: &[u8], pairing: &[u8]) -> Vec<u8> {
    let mut out;
    match id {
        0x02 => {
            out = vec![0; 37];
            // Fields 3-8, DualSense: pitch+ pitch- yaw+ yaw- roll+ roll-;
            // DS4: pitch+ yaw+ roll+ pitch- yaw- roll-.
            const FROM_DS5: [usize; 17] =
                [0, 1, 2, 3, 5, 7, 4, 6, 8, 9, 10, 11, 12, 13, 14, 15, 16];
            const DEFAULT: [i16; 17] = [
                0, 0, 0, 1024, -1024, 1024, -1024, 1024, -1024, 540, 540, 8192, -8192, 8192,
                -8192, 8192, -8192,
            ];
            let from_ds5 = calibration.len() >= 35 && calibration[0] == 0x05;
            for i in 0..17 {
                let bytes = if from_ds5 {
                    let source = 1 + FROM_DS5[i] * 2;
                    [calibration[source], calibration[source + 1]]
                } else {
                    DEFAULT[i].to_le_bytes()
                };
                out[1 + i * 2..3 + i * 2].copy_from_slice(&bytes);
            }
        }
        0x12 => {
            // Controller MAC (little-endian), then the host's.
            out = vec![0; 16];
            if pairing.len() >= 7 && pairing[0] == 0x09 {
                out[1..7].copy_from_slice(&pairing[1..7]);
            }
            out[7..9].copy_from_slice(&[0x08, 0x25]);
        }
        0xa3 => {
            // Firmware build date/time and versions.
            out = vec![0; 49];
            out[1..12].copy_from_slice(b"Sep 21 2018");
            out[17..25].copy_from_slice(b"04:50:51");
            for (offset, value) in [(33, 0x0001u16), (35, 0xb400), (37, 0x0001), (41, 0xa00b)] {
                out[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
            }
            out[47] = 0x01;
        }
        _ => out = vec![0; requested.clamp(1, 64)],
    }
    out[0] = id;
    out
}
