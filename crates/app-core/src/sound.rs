// SPDX-License-Identifier: AGPL-3.0-only
//! What the systems' sound code has in common.

use serde::Serialize;
use std::f64::consts::PI;

pub const SAMPLE_RATE: u32 = 48_000;

/// A program that plays sound.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub process_id: u64,
    pub display_name: String,
    pub executable_name: Option<String>,
    pub process_path: Option<String>,
    pub icon_path: Option<String>,
    pub icon_data_url: Option<String>,
    pub session_identifier: Option<String>,
    pub session_instance_identifier: Option<String>,
    pub state: &'static str,
    pub endpoint_name: String,
    pub is_selected: bool,
}

/// A low swell, then a series of pulses.
pub fn test_haptics(gain_percent: u16) -> Vec<[f32; 4]> {
    const FRAMES: u32 = 76_800;
    let gain = f64::from(gain_percent.min(200)) / 100.0;
    (0..FRAMES).map(|frame| {
        let time = f64::from(frame) / f64::from(SAMPLE_RATE);
        let level = if time < 0.7 {
            (PI * (time / 0.7)).sin() * (2.0 * PI * 40.0 * time).sin()
        } else if time >= 0.8 {
            (-6.0 * ((time - 0.8) % 0.25)).exp() * (2.0 * PI * 80.0 * time).sin()
        } else {
            0.0
        };
        let level = (level * gain).tanh() as f32;
        [0.0, 0.0, level, level]
    }).collect()
}
