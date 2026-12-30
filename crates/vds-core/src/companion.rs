// SPDX-License-Identifier: AGPL-3.0-only
//! DS5 Bridge companion protocol. Report layouts mirror the app's
//! src/shared/protocol.ts.

use crate::config::{ConfigDb, Profile};
use crate::control::ControllerStatus;
use crate::jsonl::{self, Field, Object};
use crate::log::{Level, Logger, Scope};
use crate::{Result, err};
use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};
use vds_protocol::persona::{HostPersona, SUPPORTED_PERSONA_MASK};
use vds_protocol::trigger::CompanionTriggerEffect;

pub const REPORT_LENGTH: usize = 64;
pub const PROTOCOL_MAJOR: u8 = 1;
pub const PROTOCOL_MINOR: u8 = 16;
pub const REMAP_BUTTONS: usize = 21;
const MAX_CHORD_BINDINGS: usize = 16;
const MAX_PENDING_EVENTS: usize = 8;

const REPORT_STATUS: u8 = 0x01;
const REPORT_COMMAND: u8 = 0x02;
const REPORT_ACK: u8 = 0x03;
const REPORT_INPUT: u8 = 0x04;
const REPORT_AUDIO_STATUS: u8 = 0x08;

const TRIGGER_TEST: Duration = Duration::from_millis(2500);
const RUMBLE_TEST: Duration = Duration::from_millis(650);

pub type Report = [u8; REPORT_LENGTH];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Ack {
    #[default]
    Ok = 0x00,
    BadMagic = 0x01,
    BadVersion = 0x02,
    InvalidValue = 0x04,
    UnknownCommand = 0x05,
    NotConnected = 0x06,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub haptics_gain_percent: u16,
    pub classic_rumble_gain_percent: u16,
    pub classic_rumble_v1: bool,
    pub haptics_buffer_length: u8,
    /// Pick the buffer length from measured Bluetooth send gaps.
    pub haptics_buffer_auto: bool,
    pub trigger_effect_intensity_percent: u16,
    pub player_led_enabled: bool,
    pub led_enabled: bool,
    pub idle_disconnect_enabled: bool,
    pub idle_disconnect_timeout_minutes: u16,
    pub speaker_volume_percent: u16,
    pub speaker_gain_level: u8,
    pub speaker_boost_db: u8,
    pub lightbar_color: [u8; 3],
    pub lightbar_brightness_percent: u8,
    pub lightbar_override_enabled: bool,
    pub mic_muted: bool,
    /// Forward the controller mic. Off by default: it degrades speaker audio.
    pub duplex_enabled: bool,
    pub mic_volume_percent: u16,
    pub mute_led_enabled: bool,
    pub mic_processing: u8,
    /// While the mic is open; 0 keeps the speaker gain level.
    pub mic_speaker_gain_level: u8,
    pub mute_button_mode: u8,
    pub mute_keyboard_usage: u8,
    pub mute_keyboard_modifiers: u8,
    pub usb_suspend_disconnect_enabled: bool,
    pub sleep_keybind_enabled: bool,
    pub speaker_volume_shortcut_enabled: bool,
    pub profile_shortcut_enabled: bool,
    pub host_persona: HostPersona,
    /// When false the daemon grabs the touchpad's evdev node.
    pub touchpad_pointer_enabled: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            haptics_gain_percent: 100,
            classic_rumble_gain_percent: 100,
            classic_rumble_v1: false,
            haptics_buffer_length: 64,
            haptics_buffer_auto: false,
            trigger_effect_intensity_percent: 100,
            player_led_enabled: true,
            led_enabled: true,
            idle_disconnect_enabled: false,
            idle_disconnect_timeout_minutes: 15,
            speaker_volume_percent: 100,
            speaker_gain_level: 1,
            speaker_boost_db: 6,
            lightbar_color: [0, 0, 255],
            lightbar_brightness_percent: 100,
            lightbar_override_enabled: false,
            mic_muted: false,
            duplex_enabled: false,
            mic_volume_percent: 100,
            mute_led_enabled: true,
            mic_processing: vds_protocol::state::MIC_ECHO_CANCEL,
            mic_speaker_gain_level: 0,
            mute_button_mode: 0,
            mute_keyboard_usage: 0,
            mute_keyboard_modifiers: 0,
            usb_suspend_disconnect_enabled: false,
            sleep_keybind_enabled: false,
            speaker_volume_shortcut_enabled: false,
            profile_shortcut_enabled: false,
            host_persona: HostPersona::DualSense,
            touchpad_pointer_enabled: true,
        }
    }
}

/// Effects requested through companion commands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Actuation {
    pub version: u64,
    /// Kept per trigger so one apply never clobbers the other's effect.
    pub persistent_left: CompanionTriggerEffect,
    pub persistent_right: CompanionTriggerEffect,
    pub test_trigger: Option<(CompanionTriggerEffect, Instant)>,
    /// Motor power and when the test ends.
    pub test_rumble: Option<(u8, Instant)>,
    /// "Turn Off Controller": vdsd drops the link, then clears this.
    pub power_off_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChordBinding {
    pub event: u8,
    /// 1 PS, 2 left Fn, 3 right Fn, 4 Mute.
    pub starter: u8,
    pub button: u8,
}

/// Mic state vdsd publishes for the AUDIO_STATUS report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioStatus {
    pub controller_ready: bool,
    pub duplex_active: bool,
    pub mic_streaming: bool,
    pub headset_plugged: bool,
    pub headset_route: bool,
    pub mic_packets_received: u32,
    pub mic_packets_dropped: u32,
    pub mic_decode_success: u32,
    pub mic_decode_fail: u32,
    pub mic_write_success: u32,
    pub mic_write_short: u32,
    pub mic_last_decoded_samples: u16,
    pub mic_last_written_bytes: u16,
    pub mic_peak_permille: u16,
}

pub struct Runtime {
    pub started_at: Instant,
    pub settings: Settings,
    pub actuation: Actuation,
    /// Target button per source button; `None` when every button is itself.
    pub button_remap: Option<[u8; REMAP_BUTTONS]>,
    pub chord_bindings: Vec<ChordBinding>,
    pending_events: VecDeque<u8>,
    pub audio_status: AudioStatus,
    pub supported_personas: u8,
    settings_revision: u16,
    last_command_id: u8,
    last_command_sequence: u8,
    last_result: Ack,
}

impl Runtime {
    pub fn new(now: Instant) -> Self {
        Self {
            started_at: now,
            settings: Settings::default(),
            actuation: Actuation::default(),
            button_remap: None,
            chord_bindings: Vec::new(),
            pending_events: VecDeque::new(),
            audio_status: AudioStatus::default(),
            supported_personas: SUPPORTED_PERSONA_MASK,
            settings_revision: 0,
            last_command_id: 0,
            last_command_sequence: 0,
            last_result: Ack::Ok,
        }
    }

    /// Queues an event for the app to poll; dropped when the queue is full.
    pub fn queue_event(&mut self, event: u8) {
        if self.pending_events.len() < MAX_PENDING_EVENTS {
            self.pending_events.push_back(event);
        }
    }

    /// Switches the mic on or off (pass-through and mute together).
    pub fn set_mic(&mut self, on: bool) {
        self.settings.duplex_enabled = on;
        self.settings.mic_muted = !on;
        self.settings_revision = self.settings_revision.wrapping_add(1);
    }

    /// Clears expired momentary effects; true when something changed.
    pub fn expire_actuation(&mut self, now: Instant) -> bool {
        let actuation = &mut self.actuation;
        let changed = actuation.test_rumble.take_if(|(_, until)| now >= *until).is_some()
            | actuation.test_trigger.take_if(|(_, until)| now >= *until).is_some();
        actuation.version += u64::from(changed);
        changed
    }

    pub fn next_actuation_deadline(&self) -> Option<Instant> {
        let rumble = self.actuation.test_rumble.map(|(_, until)| until);
        let trigger = self.actuation.test_trigger.map(|(_, until)| until);
        rumble.into_iter().chain(trigger).min()
    }

    fn uptime(&self, now: Instant) -> u32 {
        now.duration_since(self.started_at).as_secs() as u32
    }

    fn status_report(
        &self, db_path: &Path, controllers: &[ControllerStatus], now: Instant,
    ) -> Report {
        let settings = &self.settings;
        let connected = controllers.iter().find(|controller| controller.connected);
        let mut r = header(REPORT_STATUS);
        r[9] = 255; // battery unknown
        if let Some(controller) = connected {
            r[7] = 1;
            r[8] = controller_type(db_path, &controller.address);
            r[12] = 1;
            if let Some(battery) = controller.battery_status {
                r[9] = (battery & 0x0f).min(10) * 10;
                r[10] = battery >> 4;
            }
            if let Some(rssi) = controller.rssi {
                r[45] = rssi as u8;
                r[46] = 1;
            }
        }
        put_u16(&mut r, 13, settings.haptics_gain_percent);
        r[15] = settings.led_enabled.into();
        r[16] = settings.idle_disconnect_enabled.into();
        put_u16(&mut r, 17, self.settings_revision);
        r[19] = self.last_result as u8;
        // PC sleep disconnect and turning the controller off are supported.
        r[20] = 0xa0
            | if settings.usb_suspend_disconnect_enabled { 0x10 } else { 0 }
            | if settings.sleep_keybind_enabled { 0x40 } else { 0 };
        put_u32(&mut r, 21, self.uptime(now));
        // The DS5_Bridge release whose protocol this emulates.
        r[25..28].copy_from_slice(&[1, 6, 3]);
        r[28] = 0xfd | if r[8] == 2 { 0x02 } else { 0 };
        put_u16(&mut r, 29, settings.speaker_volume_percent);
        r[31..34].copy_from_slice(&settings.lightbar_color);
        r[34] = settings.lightbar_brightness_percent;
        put_u16(&mut r, 43, settings.idle_disconnect_timeout_minutes);
        r[48] = settings.host_persona as u8;
        r[49] = self.supported_personas;
        r[50] = settings.speaker_boost_db;
        r[51] = settings.mic_muted.into();
        r[57] = settings.speaker_gain_level;
        r[59] = settings.lightbar_override_enabled.into();
        r[60] = settings.mute_button_mode;
        r[61] = settings.mute_keyboard_usage;
        r[62] = settings.mute_keyboard_modifiers;
        r
    }

    fn audio_status_report(&self) -> Report {
        let status = &self.audio_status;
        let flag = |on: bool, bit: u8| if on { bit } else { 0 };
        let mut r = header(REPORT_AUDIO_STATUS);
        r[9] = flag(self.settings.duplex_enabled, 0x10)
            | flag(status.duplex_active, 0x20)
            | flag(status.controller_ready, 0x40)
            | flag(status.mic_streaming, 0x80);
        r[10] = flag(status.headset_plugged, 0x01) | flag(status.headset_route, 0x02);
        for (i, value) in [
            status.mic_packets_received, status.mic_packets_dropped, status.mic_decode_success,
            status.mic_decode_fail, status.mic_write_success, status.mic_write_short,
        ]
        .into_iter()
        .enumerate()
        {
            put_u32(&mut r, 25 + i * 4, value);
        }
        put_u16(&mut r, 57, status.mic_last_decoded_samples);
        put_u16(&mut r, 59, status.mic_last_written_bytes);
        put_u16(&mut r, 61, status.mic_peak_permille);
        r
    }

    fn ack_report(&self, now: Instant) -> Report {
        let mut r = header(REPORT_ACK);
        r[7] = self.last_command_id;
        r[8] = self.last_command_sequence;
        r[9] = self.last_result as u8;
        put_u16(&mut r, 11, self.settings_revision);
        put_u32(&mut r, 13, self.uptime(now));
        r
    }

    /// Runs one command report and records its result for the ACK report.
    pub fn command(&mut self, report: &Report, connected: bool, now: Instant, logger: &dyn Logger) {
        self.last_command_id = report[7];
        self.last_command_sequence = report[8];
        self.last_result = if report[1..5] != *b"DS5B" {
            Ack::BadMagic
        } else if report[5] != PROTOCOL_MAJOR || report[6] > PROTOCOL_MINOR {
            Ack::BadVersion
        } else {
            match self.apply(report, connected, now, logger) {
                Ok(()) => Ack::Ok,
                Err(ack) => ack,
            }
        };
        if self.last_result == Ack::Ok {
            self.settings_revision = self.settings_revision.wrapping_add(1);
            self.actuation.version += 1;
        }
    }

    fn apply(
        &mut self, report: &Report, connected: bool, now: Instant, logger: &dyn Logger,
    ) -> std::result::Result<(), Ack> {
        let settings = &mut self.settings;
        let actuation = &mut self.actuation;
        let payload = &report[11..];
        let value = u16::from_le_bytes([report[9], report[10]]);
        let [mode, target] = value.to_le_bytes();
        let on = value != 0;
        let at_most = |max: u16| if value <= max { Ok(value) } else { Err(Ack::InvalidValue) };
        let require = |valid: bool| if valid { Ok(()) } else { Err(Ack::InvalidValue) };
        let require_controller = || if connected { Ok(()) } else { Err(Ack::NotConnected) };

        match report[7] {
            0x01 => settings.haptics_gain_percent = value.min(1000),
            0x02 => settings.led_enabled = on,
            0x03 => settings.idle_disconnect_enabled = on,
            // TEST_HAPTICS, TEST_CLASSIC_RUMBLE
            0x04 | 0x14 => {
                require_controller()?;
                actuation.test_rumble = Some((0xff, now + RUMBLE_TEST));
            }
            // RESTORE_DEFAULTS
            0x05 => {
                *settings = Settings::default();
                actuation.persistent_left = Default::default();
                actuation.persistent_right = Default::default();
                actuation.test_trigger = None;
                actuation.test_rumble = None;
                self.button_remap = None;
                self.chord_bindings.clear();
                self.pending_events.clear();
            }
            0x07 => settings.speaker_volume_percent = value.min(100),
            0x08 => {
                settings.lightbar_color.copy_from_slice(&payload[..3]);
                settings.lightbar_brightness_percent = value.min(100) as u8;
            }
            0x09 => settings.lightbar_override_enabled = on,
            0x0a => {
                settings.mute_button_mode = at_most(3)? as u8;
                settings.mute_keyboard_usage = payload[0];
                settings.mute_keyboard_modifiers = payload[1];
            }
            // 0 tunes the buffer automatically (a vdsd extension).
            0x0b => {
                at_most(255)?;
                settings.haptics_buffer_auto = !on;
                if on {
                    settings.haptics_buffer_length = value.clamp(16, 128) as u8;
                }
            }
            0x0c => settings.trigger_effect_intensity_percent = at_most(100)?,
            // TEST_ADAPTIVE_TRIGGERS
            0x0d => {
                require(mode <= 2 && target <= 2)?;
                require_controller()?;
                let effect = CompanionTriggerEffect {
                    active: true,
                    mode,
                    target,
                    start_percent: 30,
                    wall_percent: 70,
                    force_percent: settings.trigger_effect_intensity_percent as u8,
                    ..Default::default()
                };
                actuation.test_trigger = Some((effect, now + TRIGGER_TEST));
            }
            // RESET_ADAPTIVE_TRIGGERS
            0x0e => {
                at_most(0)?;
                actuation.persistent_left = Default::default();
                actuation.persistent_right = Default::default();
                actuation.test_trigger = None;
            }
            0x0f => settings.usb_suspend_disconnect_enabled = on,
            0x10 => settings.sleep_keybind_enabled = on,
            // SLEEP_CONTROLLER
            0x11 => {
                require_controller()?;
                actuation.power_off_pending = true;
            }
            // Polling rate and audio-reactive haptics: accepted, not used.
            0x12 | 0x22 => {}
            0x13 => settings.classic_rumble_gain_percent = value.min(400),
            0x19 => settings.duplex_enabled = on,
            0x1a => settings.mic_volume_percent = at_most(100)?,
            0x1b => settings.mic_muted = on,
            0x1c => {
                require((1..=120).contains(&value))?;
                settings.idle_disconnect_timeout_minutes = value;
            }
            0x1d => settings.speaker_volume_shortcut_enabled = at_most(1)? == 1,
            // SET_BUTTON_REMAP
            0x1e => {
                let table: [u8; REMAP_BUTTONS] = *payload.first_chunk().unwrap();
                require(table.iter().all(|target| usize::from(*target) < REMAP_BUTTONS))?;
                let identity = table.iter().enumerate().all(|(i, target)| i == usize::from(*target));
                self.button_remap = (!identity).then_some(table);
            }
            // PREVIEW / APPLY_ADAPTIVE_TRIGGER_EFFECT
            id @ (0x1f | 0x20) => {
                let [start_percent, wall_percent, force_percent] = *payload.first_chunk().unwrap();
                let percents = [start_percent, wall_percent, force_percent];
                require(mode <= 2 && target <= 2 && percents.iter().all(|p| *p <= 100))?;
                require_controller()?;
                let effect = CompanionTriggerEffect {
                    active: id == 0x20 || force_percent > 0,
                    mode,
                    target,
                    start_percent,
                    wall_percent,
                    force_percent,
                    ..Default::default()
                };
                if id == 0x20 {
                    store_persistent(actuation, effect);
                } else {
                    actuation.test_trigger = effect.active.then_some((effect, now + TRIGGER_TEST));
                }
            }
            // SET_HOST_PERSONA
            0x21 => {
                let persona = u8::try_from(value).ok().and_then(HostPersona::from_value);
                let persona = persona.ok_or(Ack::InvalidValue)?;
                require(self.supported_personas & (1 << persona as u8) != 0)?;
                settings.host_persona = persona;
            }
            // SET_CHORD_BINDINGS: [event, starter, button] until event 0
            0x23 => {
                let bindings: Vec<_> = payload
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .take(MAX_CHORD_BINDINGS)
                    .take_while(|slot| slot[0] != 0)
                    .map(|slot| ChordBinding { event: slot[0], starter: slot[1], button: slot[2] })
                    .collect();
                require(bindings.iter().all(|binding| {
                    (1..=4).contains(&binding.starter)
                        && usize::from(binding.button) < REMAP_BUTTONS
                }))?;
                self.chord_bindings = bindings;
                self.pending_events.clear();
            }
            0x24 => settings.player_led_enabled = on,
            0x25 => settings.classic_rumble_v1 = at_most(1)? == 1,
            0x32 => {
                require((1..=7).contains(&value))?;
                settings.speaker_gain_level = value as u8;
            }
            // 0x40 and up extend the DS5 Bridge protocol.
            0x40 => settings.touchpad_pointer_enabled = on,
            // APPLY_ADAPTIVE_TRIGGER_EFFECT_V2
            0x41 => {
                let effect = parse_trigger_v2(mode, target, payload).ok_or(Ack::InvalidValue)?;
                require_controller()?;
                store_persistent(actuation, effect);
            }
            0x42 => settings.profile_shortcut_enabled = at_most(1)? == 1,
            0x43 => settings.mute_led_enabled = at_most(1)? == 1,
            0x44 => settings.mic_processing = at_most(3)? as u8,
            0x45 => settings.mic_speaker_gain_level = at_most(7)? as u8,
            0x46 => {
                require((1..=18).contains(&value))?;
                settings.speaker_boost_db = value as u8;
            }
            id => {
                logger.log(Scope::Companion, Level::Warn, &format!("unknown companion command id {id}"));
                return Err(Ack::UnknownCommand);
            }
        }
        Ok(())
    }

    /// Handles a `{"command":"companion","op":...}` control request.
    pub fn handle_request(
        &mut self,
        fields: &[Field],
        db_path: &Path,
        controllers: &[ControllerStatus],
        now: Instant,
        logger: &dyn Logger,
    ) -> Result<String> {
        const CONTEXT: &str = "companion control request";
        match jsonl::require_string(fields, "op", CONTEXT)? {
            "get" => {
                jsonl::reject_unknown(fields, &["command", "op", "report_id"], CONTEXT)?;
                let [id] = jsonl::require_array(fields, "report_id", CONTEXT)? else {
                    return err("report_id must hold a single value");
                };
                let report = match u8::try_from(*id) {
                    Ok(REPORT_STATUS) => self.status_report(db_path, controllers, now),
                    Ok(REPORT_ACK) => self.ack_report(now),
                    Ok(REPORT_AUDIO_STATUS) => self.audio_status_report(),
                    Ok(REPORT_INPUT) => {
                        let mut report = [0; REPORT_LENGTH];
                        report[0] = REPORT_INPUT;
                        report[1] = self.pending_events.pop_front().unwrap_or(0);
                        report
                    }
                    _ => return err(format!("unsupported companion report id {id}")),
                };
                Ok(Object::default().bool("OK", true).array("report", report).line())
            }
            "set" | "write" => {
                jsonl::reject_unknown(fields, &["command", "op", "report"], CONTEXT)?;
                let values = jsonl::require_array(fields, "report", CONTEXT)?;
                let Ok(values) = <&[u32; REPORT_LENGTH]>::try_from(values) else {
                    return err("companion report must be 64 bytes");
                };
                let report = values.map(|value| value as u8);
                if report[0] != REPORT_COMMAND {
                    return err(format!("unsupported companion output report id {}", report[0]));
                }
                let connected = controllers.iter().any(|controller| controller.connected);
                self.command(&report, connected, now, logger);
                Ok(Object::default().bool("OK", true).line())
            }
            _ => err("companion op must be get, set, or write"),
        }
    }
}

/// Target 0 sets both triggers, 1 the left, 2 the right.
fn store_persistent(actuation: &mut Actuation, effect: CompanionTriggerEffect) {
    if effect.target != 2 {
        actuation.persistent_left = effect;
    }
    if effect.target != 1 {
        actuation.persistent_right = effect;
    }
}

fn parse_trigger_v2(mode: u8, target: u8, payload: &[u8]) -> Option<CompanionTriggerEffect> {
    let mut effect = CompanionTriggerEffect { active: true, mode, target, ..Default::default() };
    let valid = |percents: &[u8]| percents.iter().all(|percent| *percent <= 100);
    let ok = target <= 2
        && match mode {
            0..=2 => {
                effect.start_percent = payload[0];
                effect.wall_percent = payload[1];
                effect.force_percent = payload[2];
                effect.frequency_hz = payload[3];
                valid(&payload[..3]) && (mode != 2 || payload[3] != 0)
            }
            3 => true,
            4 => {
                effect.zone_percents.copy_from_slice(&payload[..10]);
                valid(&payload[..10])
            }
            5 => {
                effect.start_percent = payload[0];
                effect.end_percent = payload[1];
                effect.force_percent = payload[2];
                effect.end_force_percent = payload[3];
                valid(&payload[..4]) && payload[1] > payload[0]
            }
            6 => {
                effect.frequency_hz = payload[0];
                effect.zone_percents.copy_from_slice(&payload[1..11]);
                payload[0] != 0 && valid(&payload[1..11])
            }
            _ => false,
        };
    ok.then_some(effect)
}

fn header(id: u8) -> Report {
    let mut report = [0; REPORT_LENGTH];
    report[..7].copy_from_slice(&[id, b'D', b'S', b'5', b'B', PROTOCOL_MAJOR, PROTOCOL_MINOR]);
    report
}

fn put_u16(report: &mut Report, offset: usize, value: u16) {
    report[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(report: &mut Report, offset: usize, value: u32) {
    report[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// 1 DualSense, 2 DualSense Edge; plain when the database is unreadable.
fn controller_type(db_path: &Path, address: &str) -> u8 {
    let edge = ConfigDb::load(db_path).is_ok_and(|db| {
        matches!(db.find(address), Ok(Some(config)) if config.profile == Profile::Dse)
    });
    if edge { 2 } else { 1 }
}
