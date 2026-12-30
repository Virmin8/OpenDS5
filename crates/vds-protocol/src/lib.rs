// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
// Copyright (C) 2026 Antonio <bleader93@gmail.com>
//
// Rust port of vds_protocol.cc, partly influenced by DS5Dongle:
// Copyright (c) 2026 awalol, released under the MIT license.
//! DualSense packets, output state, audio processing and pacing. No I/O.

pub mod audio;
pub mod frame;
pub mod opus;
pub mod pacing;
pub mod packet;
pub mod persona;
pub mod state;
pub mod trigger;

pub const SET_STATE_SIZE: usize = 47;
pub const DS_STATE_SIZE: usize = 63;
pub const HAPTICS_SAMPLE_SIZE: usize = 64;
pub const SPEAKER_OPUS_SIZE: usize = 200;
pub const MIC_OPUS_SIZE: usize = 71;
pub const USB_INPUT_REPORT_SIZE: usize = 64;
pub const AUDIO_CHANNELS: usize = 4;
pub const SPEAKER_CHANNELS: usize = 2;
pub const AUDIO_SAMPLE_RATE: usize = 48_000;
pub const HAPTICS_SAMPLE_RATE: usize = 3_000;
pub const PCM_WINDOW_FRAMES: usize = 512;

pub type DsState = [u8; DS_STATE_SIZE];
pub type HapticsChunk = [i8; HAPTICS_SAMPLE_SIZE];
pub type SpeakerChunk = [u8; SPEAKER_OPUS_SIZE];

/// Byte offsets and flag bits of the SetState block.
pub(crate) mod off {
    pub const FLAG0: usize = 0;
    pub const FLAG1: usize = 1;
    pub const RUMBLE_RIGHT: usize = 2;
    pub const HEADPHONE_VOLUME: usize = 4;
    pub const SPEAKER_VOLUME: usize = 5;
    pub const MIC_VOLUME: usize = 6;
    pub const AUDIO_CONTROL: usize = 7;
    pub const MUTE_LED: usize = 8;
    pub const POWER_SAVE: usize = 9;
    pub const RIGHT_TRIGGER: usize = 10;
    pub const LEFT_TRIGGER: usize = 21;
    pub const AUDIO_CONTROL2: usize = 37;
    pub const FLAG2: usize = 38;
    pub const LIGHT_FADE: usize = 41;
    pub const LIGHT_BRIGHTNESS: usize = 42;
    pub const PLAYER_LEDS: usize = 43;
    pub const LED_COLOR: usize = 44;

    pub const F0_HEADPHONE_VOLUME: u8 = 0x10;
    pub const F0_SPEAKER_VOLUME: u8 = 0x20;
    pub const F0_MIC_VOLUME: u8 = 0x40;
    pub const F0_AUDIO_CONTROL: u8 = 0x80;
    pub const F1_MUTE_LED: u8 = 0x01;
    pub const F1_POWER_SAVE: u8 = 0x02;
    pub const F1_AUDIO_CONTROL2: u8 = 0x80;

    pub const SPEAKER_VOLUME_MAX: u8 = 0x64;
    pub const PATH_MASK: u8 = 0x30;
    pub const PATH_HEADPHONES: u8 = 0x00;
    pub const PATH_SPEAKER: u8 = 0x30;

    pub fn with_output_path(audio_control: u8, path: u8) -> u8 {
        (audio_control & !PATH_MASK) | path
    }
}
