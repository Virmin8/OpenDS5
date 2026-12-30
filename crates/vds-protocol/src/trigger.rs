// SPDX-License-Identifier: MIT
//! Adaptive trigger effects, with the DS5 Bridge firmware's zone packing.

pub const TRIGGER_EFFECT_SIZE: usize = 11;
pub type TriggerBytes = [u8; TRIGGER_EFFECT_SIZE];

const OFF: u8 = 0x05;
const FEEDBACK: u8 = 0x21;
const SLOPE: u8 = 0x22;
const WEAPON: u8 = 0x25;
const VIBRATION: u8 = 0x26;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompanionTriggerEffect {
    pub active: bool,
    /// 0 feedback, 1 weapon, 2 vibration, 3 off, 4 multi-feedback, 5 slope,
    /// 6 multi-vibration.
    pub mode: u8,
    /// 0 both, 1 left, 2 right.
    pub target: u8,
    pub start_percent: u8,
    pub wall_percent: u8,
    pub force_percent: u8,
    pub frequency_hz: u8,
    pub zone_percents: [u8; 10],
    pub end_percent: u8,
    pub end_force_percent: u8,
}

fn strength(percent: u8) -> u8 {
    // 1-100 gives 1-8, 0 gives 0.
    (u16::from(percent.min(100)) * 8).div_ceil(100) as u8
}

fn position(percent: u8) -> u8 {
    ((percent.min(100) + 5) / 10).min(9)
}

fn frequency(percent: u8) -> u8 {
    (((u16::from(percent.min(100)) * 28 + 50) / 100) as u8).max(1)
}

fn off() -> TriggerBytes {
    let mut trigger = [0; TRIGGER_EFFECT_SIZE];
    trigger[0] = OFF;
    trigger
}

/// Per-zone strengths 0-8 (0 = inactive); off when every zone is inactive.
fn zones(effect: u8, strengths: [u8; 10]) -> TriggerBytes {
    let mut active = 0u16;
    let mut codes = 0u32;
    for (zone, strength) in strengths.into_iter().enumerate() {
        if strength > 0 {
            active |= 1 << zone;
            codes |= u32::from((strength - 1) & 7) << (3 * zone);
        }
    }
    if active == 0 {
        return off();
    }
    let mut trigger = [0; TRIGGER_EFFECT_SIZE];
    trigger[0] = effect;
    trigger[1..3].copy_from_slice(&active.to_le_bytes());
    trigger[3..7].copy_from_slice(&codes.to_le_bytes());
    trigger
}

fn zones_from(effect: u8, start: u8, strength: u8) -> TriggerBytes {
    zones(effect, std::array::from_fn(|zone| if zone >= usize::from(start) { strength } else { 0 }))
}

/// Two positions plus one byte of strength codes (weapon and slope).
fn span(effect: u8, start: u8, end: u8, codes: u8) -> TriggerBytes {
    let mut trigger = [0; TRIGGER_EFFECT_SIZE];
    trigger[0] = effect;
    trigger[1..3].copy_from_slice(&((1u16 << start) | (1 << end)).to_le_bytes());
    trigger[3] = codes;
    trigger
}

fn encode_v1(effect: &CompanionTriggerEffect) -> TriggerBytes {
    let force = strength(effect.force_percent);
    let start = position(effect.start_percent);
    if force == 0 {
        return off();
    }
    match effect.mode {
        1 => {
            let start = start.clamp(2, 7);
            let wall = position(effect.wall_percent).clamp(start + 1, 8);
            span(WEAPON, start, wall, force - 1)
        }
        2 => {
            let mut trigger = zones_from(VIBRATION, start, force);
            trigger[9] = match effect.frequency_hz {
                0 => frequency(effect.wall_percent),
                hz => hz,
            };
            trigger
        }
        _ => zones_from(FEEDBACK, start, force),
    }
}

pub fn encode_companion_trigger_effect(effect: &CompanionTriggerEffect) -> TriggerBytes {
    match effect.mode {
        3 => off(),
        4 => zones(FEEDBACK, effect.zone_percents.map(strength)),
        5 => {
            let from = strength(effect.force_percent);
            let to = strength(effect.end_force_percent);
            if from == 0 && to == 0 {
                return off();
            }
            let start = position(effect.start_percent).min(8);
            let end = position(effect.end_percent).clamp(start + 1, 9);
            span(SLOPE, start, end, from.saturating_sub(1) | (to.saturating_sub(1) << 3))
        }
        6 => {
            let mut trigger = zones(VIBRATION, effect.zone_percents.map(strength));
            if trigger[0] != OFF {
                trigger[9] = effect.frequency_hz.max(1);
            }
            trigger
        }
        _ => encode_v1(effect),
    }
}

/// Codes store strength-1. Rounds, and stays at least 1 while percent > 0.
fn scale_code(code: u8, percent: u16) -> u8 {
    let scaled = ((u32::from(code) + 1) * u32::from(percent) + 50) / 100;
    (scaled.clamp(1, 8) - 1) as u8
}

/// Scales a game's trigger effect by the global intensity; 0 turns it off.
pub fn scale_trigger_effect(trigger: &mut TriggerBytes, percent: u16) {
    if percent == 100 || !matches!(trigger[0], FEEDBACK | SLOPE | WEAPON | VIBRATION) {
        return;
    }
    if percent == 0 {
        *trigger = off();
        return;
    }
    match trigger[0] {
        WEAPON => trigger[3] = scale_code(trigger[3] & 7, percent),
        SLOPE => {
            trigger[3] =
                scale_code(trigger[3] & 7, percent) | (scale_code((trigger[3] >> 3) & 7, percent) << 3);
        }
        _ => {
            let active = u16::from_le_bytes([trigger[1], trigger[2]]);
            let mut codes = u32::from_le_bytes(trigger[3..7].try_into().unwrap());
            for zone in (0..10).filter(|zone| active & (1 << zone) != 0) {
                let shift = 3 * zone;
                let code = scale_code(((codes >> shift) & 7) as u8, percent);
                codes = (codes & !(7 << shift)) | (u32::from(code) << shift);
            }
            trigger[3..7].copy_from_slice(&codes.to_le_bytes());
        }
    }
}
