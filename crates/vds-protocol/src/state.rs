// SPDX-License-Identifier: MIT
//! The controller's output state: what the host asked for, with the companion
//! settings and vdsd's own mic/speaker routing layered on top.

use crate::off::*;
use crate::packet::*;
use crate::trigger::{TRIGGER_EFFECT_SIZE, TriggerBytes, scale_trigger_effect};
use crate::*;

pub const MIC_NOISE_CANCEL: u8 = 0x01;
pub const MIC_ECHO_CANCEL: u8 = 0x02;

const NON_PATH_MASK: u8 = 0xcf;
const MIC_SELECT_MASK: u8 = 0x03;
const MIC_SELECT_INTERNAL: u8 = 0x01;
const CONTROL_ECHO_CANCEL: u8 = 0x04;
const CONTROL_NOISE_CANCEL: u8 = 0x08;
const MIC_VOLUME_DEFAULT: u8 = 0x08;
const POWER_SAVE_MIC_MUTE: u8 = 0x10;

const INITIAL_STATE: DsState = {
    let mut s = [0; DS_STATE_SIZE];
    s[FLAG0] = 0xfd;
    s[FLAG1] = 0xf7;
    s[HEADPHONE_VOLUME] = 0x7f;
    s[SPEAKER_VOLUME] = SPEAKER_VOLUME_MAX;
    s[MIC_VOLUME] = MIC_VOLUME_DEFAULT;
    s[AUDIO_CONTROL] = 0x09;
    s[POWER_SAVE] = 0x0f;
    s[AUDIO_CONTROL2] = 0x01;
    s[FLAG2] = 0x07;
    s[LIGHT_FADE] = 0x02;
    s[LIGHT_BRIGHTNESS] = 0x01;
    s[LED_COLOR] = 0xff;
    s[LED_COLOR + 1] = 0xd7;
    s
};

/// Companion settings layered on the host's state; percents at 100 pass through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompanionOverrides {
    pub lightbar_override: bool,
    pub lightbar_enabled: bool,
    pub lightbar_color: [u8; 3],
    pub lightbar_brightness_percent: u8,
    pub player_led_enabled: bool,
    pub classic_rumble_gain_percent: u16,
    /// v1 is the compatible-vibration mode, v2 the improved emulation.
    pub classic_rumble_v1: bool,
    pub trigger_intensity_percent: u16,
    pub right_trigger: Option<TriggerBytes>,
    pub left_trigger: Option<TriggerBytes>,
    pub test_rumble_power: Option<u8>,
    pub speaker_volume_percent: u16,
    pub speaker_gain_level: u8,
    pub mic_processing: u8,
    /// While the mic is open; 0 keeps `speaker_gain_level`.
    pub mic_speaker_gain_level: u8,
}

impl Default for CompanionOverrides {
    fn default() -> Self {
        Self {
            lightbar_override: false,
            lightbar_enabled: true,
            lightbar_color: [0, 0, 255],
            lightbar_brightness_percent: 100,
            player_led_enabled: true,
            classic_rumble_gain_percent: 100,
            classic_rumble_v1: false,
            trigger_intensity_percent: 100,
            right_trigger: None,
            left_trigger: None,
            test_rumble_power: None,
            speaker_volume_percent: 100,
            speaker_gain_level: 1,
            mic_processing: MIC_ECHO_CANCEL,
            mic_speaker_gain_level: 0,
        }
    }
}

/// State the host wrote, saved while a native game owns the controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostState {
    state: DsState,
    light_color: [u8; 3],
    light_brightness: u8,
    emulate_light_brightness: bool,
}

pub struct DsOutputState {
    host: HostState,
    effective: DsState,
    companion: CompanionOverrides,
    headphones_volume: u8,
    mic_volume: u8,
    audio_control: u8,
    output_path: u8,
    audio_control2: u8,
    power_save: u8,
    stream_active: bool,
    stream_headset: bool,
    mic_active: bool,
    mic_mute_led: bool,
    /// From the first mic report on, the mic stays muted unless open.
    mic_owned: bool,
    mic_hw_muted: bool,
    headset_mic: bool,
    report_sequence: u8,
    mic_sequence: u8,
}

fn scale_byte(value: u8, percent: u16) -> u8 {
    (u32::from(value) * u32::from(percent) / 100).min(255) as u8
}

impl Default for DsOutputState {
    fn default() -> Self {
        let s = INITIAL_STATE;
        let mut this = Self {
            host: HostState {
                state: s,
                light_color: [s[LED_COLOR], s[LED_COLOR + 1], s[LED_COLOR + 2]],
                light_brightness: s[LIGHT_BRIGHTNESS],
                emulate_light_brightness: false,
            },
            effective: s,
            companion: Default::default(),
            headphones_volume: s[HEADPHONE_VOLUME],
            mic_volume: s[MIC_VOLUME],
            audio_control: s[AUDIO_CONTROL] & NON_PATH_MASK,
            output_path: s[AUDIO_CONTROL] & PATH_MASK,
            audio_control2: s[AUDIO_CONTROL2],
            power_save: s[POWER_SAVE],
            stream_active: false,
            stream_headset: false,
            mic_active: false,
            mic_mute_led: false,
            mic_owned: false,
            mic_hw_muted: true,
            headset_mic: false,
            report_sequence: 0,
            mic_sequence: 0,
        };
        this.recompute();
        this
    }
}

impl DsOutputState {
    pub fn state(&self) -> &DsState {
        &self.effective
    }

    pub fn companion_overrides(&self) -> &CompanionOverrides {
        &self.companion
    }

    pub fn set_companion_overrides(&mut self, overrides: CompanionOverrides) {
        self.companion = overrides;
        self.recompute();
    }

    pub fn host_state(&self) -> HostState {
        self.host.clone()
    }

    /// Restores a snapshot; the current speaker routing is kept.
    pub fn restore_host_state(&mut self, snapshot: HostState) {
        self.host = snapshot;
        self.set_audio_out_stream_active(self.stream_active, self.stream_headset);
    }

    pub fn set_mic_mute_led(&mut self, on: bool) {
        self.mic_mute_led = on;
        self.recompute();
    }

    pub fn set_headset_mic_plugged(&mut self, plugged: bool) {
        self.headset_mic = plugged;
        self.host.state[FLAG0] |= F0_MIC_VOLUME | F0_AUDIO_CONTROL;
        self.host.state[MIC_VOLUME] = self.mic_volume;
        self.apply_mic_select();
        self.recompute();
    }

    pub fn set_audio_out_stream_active(&mut self, active: bool, headset: bool) {
        self.stream_active = active;
        self.stream_headset = headset;
        let to_speaker = active && !headset;
        self.output_path = if to_speaker { PATH_SPEAKER } else { PATH_HEADPHONES };
        let s = &mut self.host.state;
        s[FLAG0] |= F0_AUDIO_CONTROL;
        s[HEADPHONE_VOLUME] = self.headphones_volume;
        if to_speaker {
            s[FLAG0] |= F0_SPEAKER_VOLUME;
            s[FLAG1] |= F1_AUDIO_CONTROL2;
            // Hardware volume stays at max: SpeakerEnhancer applies the level.
            s[SPEAKER_VOLUME] = SPEAKER_VOLUME_MAX;
            s[AUDIO_CONTROL2] = 0x02;
        } else {
            if active {
                s[FLAG0] |= F0_HEADPHONE_VOLUME;
            }
            s[FLAG0] &= !F0_SPEAKER_VOLUME;
            s[FLAG1] &= !F1_AUDIO_CONTROL2;
            s[SPEAKER_VOLUME] = 0;
            s[AUDIO_CONTROL2] = 0;
        }
        s[AUDIO_CONTROL] = with_output_path(self.audio_control, self.output_path);
        self.recompute();
    }

    /// Applies a host USB output report (with or without its report ID).
    pub fn apply_usb_output_report(&mut self, report: &[u8]) -> bool {
        let update: &[u8; SET_STATE_SIZE] = match report {
            [0x02, rest @ ..] if rest.len() >= SET_STATE_SIZE => rest.first_chunk().unwrap(),
            _ => match report.try_into() {
                Ok(update) => update,
                Err(_) => return false,
            },
        };
        let (flag0, flag1, flag2) = (update[FLAG0], update[FLAG1], update[FLAG2]);
        let allow = |flags: u8, bit: u8| flags & (1 << bit) != 0;
        let s = &mut self.host.state;
        let copy = |s: &mut DsState, offset: usize, len: usize| {
            s[offset..offset + len].copy_from_slice(&update[offset..offset + len]);
        };

        s[FLAG0] = (s[FLAG0] & !0x03) | (flag0 & 0x03);
        s[FLAG2] = (s[FLAG2] & !0x04) | (flag2 & 0x04);
        if flag0 & 0x03 != 0 {
            copy(s, RUMBLE_RIGHT, 2);
        }
        if allow(flag0, 4) {
            s[FLAG0] |= F0_HEADPHONE_VOLUME;
            self.headphones_volume = update[HEADPHONE_VOLUME];
            copy(s, HEADPHONE_VOLUME, 1);
        }
        if allow(flag0, 5) {
            s[FLAG0] |= F0_SPEAKER_VOLUME;
            copy(s, SPEAKER_VOLUME, 1);
        }
        if allow(flag0, 6) {
            s[FLAG0] |= F0_MIC_VOLUME;
            self.mic_volume = update[MIC_VOLUME];
            copy(s, MIC_VOLUME, 1);
        }
        if allow(flag0, 7) {
            let requested = update[AUDIO_CONTROL];
            if requested & NON_PATH_MASK != 0 {
                self.audio_control = requested & NON_PATH_MASK;
            }
            self.output_path = requested & PATH_MASK;
            self.apply_mic_select();
        }
        let s = &mut self.host.state;
        if allow(flag1, 7) {
            s[FLAG1] |= F1_AUDIO_CONTROL2;
            self.audio_control2 = update[AUDIO_CONTROL2];
            copy(s, AUDIO_CONTROL2, 1);
        }
        if allow(flag1, 1) {
            s[FLAG1] |= F1_POWER_SAVE;
            self.power_save = update[POWER_SAVE];
            copy(s, POWER_SAVE, 1);
        }
        if allow(flag0, 5) && update[SPEAKER_VOLUME] != 0 {
            s[FLAG0] |= F0_AUDIO_CONTROL | F0_SPEAKER_VOLUME;
            s[FLAG1] |= F1_AUDIO_CONTROL2;
            s[AUDIO_CONTROL] = with_output_path(self.audio_control, PATH_SPEAKER);
            s[AUDIO_CONTROL2] = self.audio_control2;
        }
        if allow(flag1, 0) {
            copy(s, MUTE_LED, 1);
        }
        if allow(flag0, 2) {
            copy(s, RIGHT_TRIGGER, TRIGGER_EFFECT_SIZE);
        }
        if allow(flag0, 3) {
            copy(s, LEFT_TRIGGER, TRIGGER_EFFECT_SIZE);
        }
        if allow(flag2, 1) {
            copy(s, LIGHT_FADE, 1);
        }
        let brightness_changed = allow(flag2, 0);
        if brightness_changed {
            copy(s, LIGHT_BRIGHTNESS, 1);
            self.host.light_brightness = update[LIGHT_BRIGHTNESS];
            self.host.emulate_light_brightness = true;
        }
        if allow(flag1, 4) {
            copy(s, PLAYER_LEDS, 1);
        }
        let color_changed = allow(flag1, 2);
        if color_changed {
            copy(s, LED_COLOR, 3);
            self.host.light_color.copy_from_slice(&update[LED_COLOR..LED_COLOR + 3]);
        }
        if self.host.emulate_light_brightness && (brightness_changed || color_changed) {
            let scale: u16 = match self.host.light_brightness {
                1 => 128,
                2 => 64,
                _ => 255,
            };
            for (i, color) in self.host.light_color.into_iter().enumerate() {
                s[LED_COLOR + i] = ((u16::from(color) * scale + 127) / 255) as u8;
            }
        }
        self.recompute();
        true
    }

    pub fn build_bt_state_report(&mut self) -> [u8; BT_STATE_REPORT_SIZE] {
        let mut report = self.state_report_header();
        report[3..3 + SET_STATE_SIZE].copy_from_slice(&self.effective[..SET_STATE_SIZE]);
        fill_output_report_checksum(&mut report);
        report
    }

    pub fn build_bt_init_report(&self) -> [u8; BT_INIT_REPORT_SIZE] {
        let mut report = [0; BT_INIT_REPORT_SIZE];
        report[..4].copy_from_slice(&[0x32, 0x10, 0x90, DS_STATE_SIZE as u8]);
        report[4..4 + DS_STATE_SIZE].copy_from_slice(&self.effective);
        fill_output_report_checksum(&mut report);
        report
    }

    /// Opens or closes the controller's mic stream.
    pub fn build_bt_mic_report(&mut self, active: bool, buffer: u8) -> [u8; BT_INIT_REPORT_SIZE] {
        let mut report = [0; BT_INIT_REPORT_SIZE];
        report[..5].copy_from_slice(&[
            0x32, self.mic_sequence << 4, 0x91, 0x07, if active { 0xff } else { 0xfe },
        ]);
        report[5..10].fill(buffer);
        report[10..13].copy_from_slice(&[self.mic_sequence, 0x92, 0x40]);
        self.mic_sequence = (self.mic_sequence + 1) & 0x0f;
        fill_output_report_checksum(&mut report);
        report
    }

    pub fn build_bt_mic_state_report(
        &mut self, active: bool, muted: bool,
    ) -> [u8; BT_STATE_REPORT_SIZE] {
        let open = active && !muted;
        let power_save = if open {
            self.power_save & !POWER_SAVE_MIC_MUTE
        } else {
            self.power_save | POWER_SAVE_MIC_MUTE
        };
        let control = if active { self.mic_audio_control() } else { self.audio_control };
        let audio_control = with_output_path(control, self.output_path);
        let mic_volume = if open { self.open_mic_volume() } else { 0 };
        const FLAGS0: u8 = F0_MIC_VOLUME | F0_AUDIO_CONTROL;
        const FLAGS1: u8 = F1_MUTE_LED | F1_POWER_SAVE | F1_AUDIO_CONTROL2;

        let s = &mut self.host.state;
        s[FLAG0] |= FLAGS0;
        s[FLAG1] |= FLAGS1;
        s[MIC_VOLUME] = mic_volume;
        s[AUDIO_CONTROL] = audio_control;
        s[AUDIO_CONTROL2] = self.audio_control2;
        s[MUTE_LED] = u8::from(muted);
        s[POWER_SAVE] = power_save;
        self.mic_mute_led = muted;
        self.mic_owned = true;
        self.mic_hw_muted = !open;
        self.mic_active = active;
        self.recompute();

        let mut report = self.state_report_header();
        let body = &mut report[3..];
        body[FLAG0] = FLAGS0;
        body[FLAG1] = FLAGS1;
        body[MIC_VOLUME] = mic_volume;
        body[AUDIO_CONTROL] = audio_control;
        body[MUTE_LED] = u8::from(muted);
        body[POWER_SAVE] = power_save;
        // Effective, so the companion speaker gain survives mic open/close.
        body[AUDIO_CONTROL2] = self.effective[AUDIO_CONTROL2];
        fill_output_report_checksum(&mut report);
        report
    }

    fn state_report_header(&mut self) -> [u8; BT_STATE_REPORT_SIZE] {
        let mut report = [0; BT_STATE_REPORT_SIZE];
        report[..3].copy_from_slice(&[BT_STATE_REPORT_ID, self.report_sequence << 4, 0x10]);
        self.report_sequence = (self.report_sequence + 1) & 0x0f;
        report
    }

    fn open_mic_volume(&self) -> u8 {
        if self.mic_volume != 0 { self.mic_volume } else { MIC_VOLUME_DEFAULT }
    }

    /// The host's mic select with the companion's processing bits.
    fn mic_audio_control(&self) -> u8 {
        let mut control = self.audio_control & !(CONTROL_ECHO_CANCEL | CONTROL_NOISE_CANCEL);
        if self.companion.mic_processing & MIC_NOISE_CANCEL != 0 {
            control |= CONTROL_NOISE_CANCEL;
        }
        if self.companion.mic_processing & MIC_ECHO_CANCEL != 0 {
            control |= CONTROL_ECHO_CANCEL;
        }
        control
    }

    fn apply_mic_select(&mut self) {
        let select = if self.headset_mic { 0 } else { MIC_SELECT_INTERNAL };
        self.audio_control = (self.audio_control & !MIC_SELECT_MASK) | select;
        self.host.state[FLAG0] |= F0_AUDIO_CONTROL;
        self.host.state[AUDIO_CONTROL] = with_output_path(self.audio_control, self.output_path);
    }

    fn recompute(&mut self) {
        let mic_control = self.mic_audio_control();
        let open_mic_volume = self.open_mic_volume();
        let companion = &self.companion;
        let mut s = self.host.state;

        let brightness = u16::from(companion.lightbar_brightness_percent);
        if companion.lightbar_override {
            s[FLAG1] |= 0x04;
            for (i, color) in companion.lightbar_color.into_iter().enumerate() {
                s[LED_COLOR + i] =
                    if companion.lightbar_enabled { scale_byte(color, brightness) } else { 0 };
            }
        } else if brightness != 100 {
            // Still dims whatever color is active.
            s[FLAG1] |= 0x04;
            for color in &mut s[LED_COLOR..LED_COLOR + 3] {
                *color = scale_byte(*color, brightness);
            }
        }

        s[FLAG1] |= F1_MUTE_LED;
        s[MUTE_LED] = u8::from(self.mic_mute_led);

        // hid-playstation's output carries its own mic mute, which would
        // silence an open mic, so vdsd owns it once it drives the mic.
        if self.mic_owned {
            s[FLAG1] |= F1_POWER_SAVE;
            if self.mic_hw_muted {
                s[POWER_SAVE] |= POWER_SAVE_MIC_MUTE;
            } else {
                s[POWER_SAVE] &= !POWER_SAVE_MIC_MUTE;
                s[FLAG0] |= F0_MIC_VOLUME;
                s[MIC_VOLUME] = open_mic_volume;
            }
            if self.mic_active {
                s[FLAG0] |= F0_AUDIO_CONTROL;
                s[AUDIO_CONTROL] = with_output_path(mic_control, s[AUDIO_CONTROL] & PATH_MASK);
            }
        }

        if !companion.player_led_enabled {
            s[FLAG1] |= 0x10;
            s[PLAYER_LEDS] = 0;
        }

        let motors = RUMBLE_RIGHT..RUMBLE_RIGHT + 2;
        if let Some(power) = companion.test_rumble_power {
            s[FLAG0] |= 0x02;
            s[motors.clone()].fill(power);
        } else {
            for motor in &mut s[motors.clone()] {
                *motor = scale_byte(*motor, companion.classic_rumble_gain_percent);
            }
        }
        // Pick the rumble mode only while the motors run: a zero-motor stop
        // passes through so the game's handback to the audio path works.
        if s[FLAG0] & 0x02 != 0 && s[motors].iter().any(|motor| *motor != 0) {
            if companion.classic_rumble_v1 {
                s[FLAG0] |= 0x01;
                s[FLAG2] &= !0x0c;
            } else {
                s[FLAG0] &= !0x01;
                s[FLAG2] |= 0x0c;
            }
        }

        for (offset, flag, effect) in [
            (RIGHT_TRIGGER, 0x04, &companion.right_trigger),
            (LEFT_TRIGGER, 0x08, &companion.left_trigger),
        ] {
            let bytes: &mut TriggerBytes =
                (&mut s[offset..offset + TRIGGER_EFFECT_SIZE]).try_into().unwrap();
            match effect {
                Some(effect) => {
                    *bytes = *effect;
                    s[FLAG0] |= flag;
                }
                None => scale_trigger_effect(bytes, companion.trigger_intensity_percent),
            }
        }

        // Own the speaker path and preamp only while the speaker streams.
        if self.stream_active && !self.stream_headset {
            s[FLAG0] |= F0_AUDIO_CONTROL | F0_SPEAKER_VOLUME;
            // Mic bits only while it records: they change the speaker's sound.
            s[AUDIO_CONTROL] = if self.mic_active {
                with_output_path(mic_control, PATH_SPEAKER)
            } else {
                PATH_SPEAKER
            };
            s[FLAG1] |= F1_AUDIO_CONTROL2;
            let gain = if self.mic_active && companion.mic_speaker_gain_level != 0 {
                companion.mic_speaker_gain_level
            } else {
                companion.speaker_gain_level
            };
            s[AUDIO_CONTROL2] = (s[AUDIO_CONTROL2] & 0xf8) | gain.clamp(1, 7);
        }
        self.effective = s;
    }
}

/// What the controller holds after an audio packet built from `state`: those
/// omit the mic/power-save fields, which stay as they were in `previous`.
pub fn state_after_audio_packet(previous: Option<&DsState>, state: &DsState) -> DsState {
    const MIC1: u8 = F1_MUTE_LED | F1_POWER_SAVE;
    let prior = previous.copied().unwrap_or([0; DS_STATE_SIZE]);
    let mut result = *state;
    result[FLAG0] = (state[FLAG0] & !F0_MIC_VOLUME) | (prior[FLAG0] & F0_MIC_VOLUME);
    result[FLAG1] = (state[FLAG1] & !MIC1) | (prior[FLAG1] & MIC1);
    for field in [MIC_VOLUME, MUTE_LED, POWER_SAVE] {
        result[field] = prior[field];
    }
    result
}
