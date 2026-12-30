// SPDX-License-Identifier: AGPL-3.0-only
//! The link to vdsd or a Pico bridge: keeps the controller set up as the
//! settings say and reports its state.

mod calls;
mod setters;
mod snapshot;

pub use snapshot::{Diagnostics, FirmwareUpdate, HidDevice, State, Traces, Transition};

use crate::battery::{BatteryEstimator, Learned};
use crate::game_settings::{Selections, Service};
use crate::keys;
use crate::protocol::{
    self, AudioStatus, BridgeAck, BridgeStatus, Command, ErrorCode, HostPersonaMode, MAX_CHORDS,
    MuteButtonMode, MuteKeyboardBehavior, PROTOCOL_MAJOR, PROTOCOL_MINOR, ProtocolError, Report,
    ack, report_id, shortcut_event,
};
use crate::settings::{
    BassFocus, ChordFunction, ChordKind, HapticsAttack, HapticsMode, HapticsRelease,
    HapticsResponse, HapticsSource, SettingAction, Settings, game_settings_id, is_game_settings_id,
};
use crate::settings_store::SettingsStore;
use crate::signal::SignalWatch;
use crate::trigger_engine::{Sink, Trigger};
use crate::trigger_profiles::Effect;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use snapshot::{FullDiagnostics, Snapshot, essence};
use std::path::{Path, PathBuf};

const POLL_MS: u64 = 500;
const TRANSITION_POLL_MS: u64 = 50;
const SHORTCUT_POLL_MS: u64 = 50;
const SHORTCUT_RETRY_MS: u64 = 250;
/// While the bridge answers, the device list is only for the diagnostics.
const DEVICES_MAX_AGE_MS: u64 = 10_000;

const HAPTICS_RETRY_MS: u64 = 5_000;
/// While the bridge itself plays the audio that the haptics follow.
const HAPTICS_BYPASS_RETRY_MS: u64 = 2_000;

const TRANSITION_TIMEOUT_MS: u64 = 8_000;
const RECONNECT_GRACE_MS: u64 = 5_000;
const OUTPUT_RESTORE_GRACE_MS: u64 = 4_000;
const OUTPUT_RESTORE_RETRY_MS: u64 = 500;
/// The controller's microphone can appear a while after its settings.
const MIC_MUTE_AGAIN_MS: u64 = 3_000;

const MIN_FIRMWARE: &str = "1.6.1";
const BUNDLED_FIRMWARE: &str = "1.6.3";
const FIRMWARE_MESSAGE: &str = "Firmware 1.6.1 update required";
const NOT_CONNECTED: &str = "No companion bridge is connected.";

const LOW_BATTERY: u8 = 20;
const CRITICAL_BATTERY: u8 = 10;
const WARNING_BRIGHTNESS: u16 = 60;
const CHARGING: u8 = 1;
const CHARGE_COMPLETE: u8 = 2;

/// With a headset plugged in, power saving caps everything at this.
const POWER_SAVING_CAP: u16 = 60;
const MAX_GAIN: u16 = 200;
const MAX_BOOSTED_GAIN: u16 = 500;

/// A connection to vdsd or a Pico.
pub trait Transport: Send {
    fn path(&self) -> &str;
    fn get(&mut self, report_id: u8) -> Result<Vec<u8>>;
    fn send(&mut self, report: &Report) -> Result<()>;
}

/// How the haptics follow the audio of the system or a program.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioHaptics {
    pub source: HapticsSource,
    pub gain_percent: u16,
    pub bass_focus: BassFocus,
    pub response: HapticsResponse,
    pub attack: HapticsAttack,
    pub release: HapticsRelease,
    pub persona: HostPersonaMode,
}

/// What became of `Host::set_audio_haptics`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioHapticsEvent {
    Playing,
    /// It stopped by itself, or never started.
    Stopped(String),
    /// The audio already goes to the controller, so it makes the haptics.
    Bypassed,
    /// The audio goes elsewhere now.
    RouteChanged,
}

/// The computer. Nothing here may take long.
pub trait Host {
    fn now(&self) -> u64;
    fn open(&mut self) -> Result<Box<dyn Transport>>;
    fn hid_devices(&mut self) -> Vec<HidDevice>;
    /// Presses these keys together, then releases them.
    fn press_keys(&mut self, codes: Vec<u8>);
    /// Mutes the controller's microphone for the computer's programs.
    fn set_mic_muted(&mut self, muted: bool);
    /// Starts, changes or stops the haptics that follow audio.
    fn set_audio_haptics(&mut self, haptics: Option<AudioHaptics>);
    fn output_is_bridge(&mut self) -> bool;
    fn set_output_to_bridge(&mut self, persona: HostPersonaMode) -> Result<()>;
}

/// What a command's answer has to say.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// Nothing: the command may be refused.
    Any,
    Accepted,
    /// Accepted, and the settings revision went up.
    Changed,
}

struct ActiveTransition {
    shown: Transition,
    /// Lost connections are expected until then.
    until: u64,
    completed: bool,
}

/// Sound goes back to the bridge once it is another controller.
struct OutputRestore {
    persona: HostPersonaMode,
    until: u64,
    next_at: u64,
}

#[derive(PartialEq)]
enum HapticsState {
    Off,
    On,
    /// The controller itself follows the audio it plays.
    PassedThrough,
}

pub struct Bridge<H> {
    pub host: H,
    store: SettingsStore,
    user_data: PathBuf,
    /// vdsd has a single microphone switch and more commands than a Pico.
    vdsd: bool,

    device: Option<Box<dyn Transport>>,
    sequence: u8,
    /// The protocol version of older Pico firmware.
    older_minor: Option<u8>,

    state: State,
    message: String,
    status: Option<BridgeStatus>,
    diagnostics: Diagnostics,
    devices: Vec<HidDevice>,
    devices_at: Option<u64>,
    audio_status: Option<AudioStatus>,
    battery: BatteryEstimator,
    battery_minutes_left: Option<u32>,
    last_essence: Value,

    poll_at: u64,
    shortcut_poll_at: u64,
    /// Where the settings of this connection went, and whether they did.
    session_path: Option<String>,
    last_uptime: Option<u32>,
    applied: bool,

    transition: Option<ActiveTransition>,
    output_restore: Option<OutputRestore>,

    haptics: HapticsState,
    haptics_retry_at: u64,
    power_saving: Option<bool>,
    battery_warning_shown: bool,
    mic_mute_at: Option<u64>,

    /// Notifications to show.
    pub toasts: Vec<String>,
    signal: SignalWatch,
    was_connected: Option<bool>,
    previous_power_state: Option<u8>,
    low_battery_shown: bool,
}

fn version(text: &str) -> Option<[u32; 3]> {
    let mut version = [0; 3];
    for (part, text) in version.iter_mut().zip(text.split('.')) {
        let digits = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
        *part = text[..digits].parse().ok()?;
    }
    Some(version)
}

fn is_older(firmware: &str, than: &str) -> bool {
    version(firmware).is_some_and(|firmware| Some(firmware) < version(than))
}

fn is_charging(status: &BridgeStatus) -> bool {
    matches!(status.raw_power_state, CHARGING | CHARGE_COMPLETE)
}

/// The lightbar color for a low battery, while there is a reason to warn.
fn battery_warning(status: &BridgeStatus, settings: &Settings) -> Option<[u8; 3]> {
    let percent = status.battery_percent.filter(|percent| *percent <= LOW_BATTERY)?;
    let due = settings.lightbar_battery_warning_enabled && status.controller_connected;
    (due && !is_charging(status))
        .then_some(if percent <= CRITICAL_BATTERY { [255, 24, 24] } else { [255, 128, 0] })
}

/// `#rrggbb`; settings only hold valid colors.
fn rgb(color: &str) -> [u8; 3] {
    let channel = |at| color.get(at..at + 2).and_then(|hex| u8::from_str_radix(hex, 16).ok());
    [1, 3, 5].map(|at| channel(at).unwrap_or(0))
}

fn mic_live(settings: &Settings) -> bool {
    settings.profile.duplex_mic_enabled && !settings.profile.mic_muted
}

fn persona_name(persona: HostPersonaMode) -> &'static str {
    match persona {
        HostPersonaMode::DualSense => "DualSense",
        HostPersonaMode::Xbox => "Xbox Controller",
        HostPersonaMode::Ds4 => "DualShock 4",
    }
}

fn mute_key_options(modifiers: u16, behavior: MuteKeyboardBehavior, chord_starter: bool) -> u8 {
    let mut options = modifiers as u8 & protocol::MUTE_KEYBOARD_MODIFIER_MASK;
    if behavior == MuteKeyboardBehavior::Hold {
        options |= protocol::MUTE_KEYBOARD_HOLD_FLAG;
    }
    if chord_starter {
        options |= protocol::MUTE_KEYBOARD_CHORD_STARTER_FLAG;
    }
    options
}

fn feedback_gain_max(settings: &Settings) -> u16 {
    if settings.profile.feedback_boost_enabled { MAX_BOOSTED_GAIN } else { MAX_GAIN }
}

impl<H: Host> Bridge<H> {
    pub fn new(host: H, store: SettingsStore, user_data: &Path, vdsd: bool) -> Self {
        Self {
            host,
            store,
            user_data: user_data.into(),
            vdsd,
            device: None,
            sequence: 0,
            older_minor: None,
            state: State::NoBridge,
            message: "No bridge detected".into(),
            status: None,
            diagnostics: Diagnostics::default(),
            devices: Vec::new(),
            devices_at: None,
            audio_status: None,
            battery: BatteryEstimator::new(Learned::load(user_data)),
            battery_minutes_left: None,
            last_essence: Value::Null,
            poll_at: 0,
            shortcut_poll_at: 0,
            session_path: None,
            last_uptime: None,
            applied: false,
            transition: None,
            output_restore: None,
            haptics: HapticsState::Off,
            haptics_retry_at: 0,
            power_saving: None,
            battery_warning_shown: false,
            mic_mute_at: None,
            toasts: Vec::new(),
            signal: SignalWatch::default(),
            was_connected: None,
            previous_power_state: None,
            low_battery_shown: false,
        }
    }

    pub fn settings(&self) -> &Settings {
        self.store.get()
    }

    pub fn status(&self) -> Option<&BridgeStatus> {
        self.status.as_ref()
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn controller_connected(&self) -> bool {
        self.status.as_ref().is_some_and(|status| status.controller_connected)
    }

    pub fn battery_minutes_left(&self) -> Option<u32> {
        self.battery_minutes_left
    }

    /// The controller the computer sees.
    pub fn persona(&self) -> HostPersonaMode {
        self.status.as_ref().map_or(self.settings().profile.host_persona_mode, |s| s.host_persona_mode)
    }

    pub fn snapshot(&self) -> Value {
        let mut settings = self.settings().clone();
        if let Some(status) = &self.status {
            settings.idle_disconnect_timeout_minutes = status.idle_disconnect_timeout_minutes as u8;
        }
        let transition = self.active_transition()
            .filter(|transition| !transition.completed || self.state == State::Transitioning);
        json!(Snapshot {
            state: self.state,
            message: &self.message,
            status: &self.status,
            settings,
            diagnostics: FullDiagnostics {
                basic: &self.diagnostics,
                raw_devices: &self.devices,
                traces: &Traces::default(),
                audio_status: &self.audio_status,
            },
            persona_transition: transition.map(|transition| transition.shown.clone()),
            battery_minutes_left: self.battery_minutes_left,
        })
    }

    /// The snapshot, if it differs from the last one in something that
    /// matters.
    pub fn changed_snapshot(&mut self) -> Option<Value> {
        let snapshot = self.snapshot();
        let essence = essence(snapshot.clone());
        (essence != self.last_essence).then(|| {
            self.last_essence = essence;
            snapshot
        })
    }

    /// Leaves the bridge alone for a while.
    pub fn pause(&mut self, ms: u64) {
        self.poll_at = self.poll_at.max(self.host.now() + ms);
    }

    /// Does what is due. Returns whether the snapshot may have changed.
    pub fn tick(&mut self) -> bool {
        let now = self.host.now();
        if self.mic_mute_at.is_some_and(|at| now >= at) {
            self.mic_mute_at = None;
            self.apply_mic_mute();
        }
        if now >= self.poll_at {
            self.poll();
            return true;
        }
        now >= self.shortcut_poll_at && self.poll_shortcut()
    }

    /// The next time `tick` has something to do.
    pub fn next_tick(&self) -> u64 {
        self.poll_at.min(self.shortcut_poll_at).min(self.mic_mute_at.unwrap_or(u64::MAX))
    }

    pub fn close(&mut self) {
        self.device = None;
        self.audio_status = None;
        self.older_minor = None;
        self.power_saving = None;
        self.stop_audio_haptics();
    }

    // The connection.

    /// Reads the status, connecting first if needed. `None` when nothing
    /// answers; an answer that makes no sense is an error.
    fn read_status(&mut self) -> std::result::Result<Option<BridgeStatus>, ProtocolError> {
        if self.device.is_none() {
            let Ok(device) = self.host.open() else { return Ok(None) };
            self.device = Some(device);
            self.session_path = None;
            self.last_uptime = None;
            self.applied = false;
            self.shortcut_poll_at = 0;
        }
        let Some(report) = self.device.as_mut().and_then(|device| device.get(report_id::STATUS).ok())
        else {
            self.close();
            return Ok(None);
        };
        let status = protocol::parse_status(&report);
        self.older_minor = match &status {
            Err(error) if error.code == ErrorCode::BadVersion => {
                let version = protocol::report_version(&report, report_id::STATUS).ok();
                version.filter(|(major, _)| *major == PROTOCOL_MAJOR).map(|(_, minor)| minor)
            }
            _ => None,
        };
        status.map(Some)
    }

    fn connect(&mut self) -> Result<()> {
        if self.device.is_none() {
            self.read_status()?;
        }
        if self.device.is_some() { Ok(()) } else { Err(NOT_CONNECTED.into()) }
    }

    /// Sends a command and reads its answer.
    fn exchange(&mut self, command: Command, value: u16, payload: &[u8], minor: u8) -> Result<BridgeAck> {
        let device = self.device.as_mut().ok_or(NOT_CONNECTED)?;
        self.sequence = self.sequence.wrapping_add(1);
        let sequence = self.sequence;
        device.send(&protocol::command_report(command as u8, sequence, value, payload, minor))?;
        let ack = protocol::parse_ack(&device.get(report_id::ACK)?, minor != PROTOCOL_MINOR)?;
        self.diagnostics.last_ack = Some(ack.clone());
        if (ack.command_id, ack.command_sequence) != (command as u8, sequence) {
            return Err(self.refused(format!(
                "Stale companion ACK: expected command 0x{:02x} sequence {sequence}, received command 0x{:02x} sequence {}.",
                command as u8, ack.command_id, ack.command_sequence,
            )));
        }
        Ok(ack)
    }

    /// Notes the error for the diagnostics.
    fn refused(&mut self, message: String) -> Error {
        self.diagnostics.last_error = Some(message.clone());
        message.into()
    }

    fn send_with(&mut self, command: Command, value: u16, payload: &[u8], expect: Expect) -> Result<()> {
        self.connect()?;
        let previous_revision = self.diagnostics.settings_revision;
        let ack = self.exchange(command, value, payload, PROTOCOL_MINOR)?;
        self.diagnostics.settings_revision = Some(ack.settings_revision);
        self.diagnostics.last_error = None;
        if ack.result_code != ack::OK {
            let error = self.refused(protocol::ack_message(ack.result_code));
            return if expect == Expect::Any { Ok(()) } else { Err(error) };
        }
        if expect == Expect::Changed && previous_revision == Some(ack.settings_revision) {
            return Err(self.refused(
                "Firmware accepted the setting but did not advance settings_revision.".into(),
            ));
        }
        Ok(())
    }

    fn send(&mut self, command: Command, value: impl Into<u16>, expect: Expect) -> Result<()> {
        self.send_with(command, value.into(), &[], expect)
    }

    /// Restarts a Pico as a USB drive for new firmware. Older firmware is
    /// fine, and so is that the Pico is gone before it can answer.
    pub fn enter_bootloader(&mut self) -> Result<()> {
        if let Err(error) = self.connect()
            && self.device.is_none()
        {
            return Err(error);
        }
        let minor = self.older_minor.unwrap_or(PROTOCOL_MINOR);
        match self.exchange(Command::EnterBootloader, 0, &[], minor) {
            Ok(ack) if ack.result_code == ack::OK => Ok(()),
            Ok(ack) => Err(self.refused(protocol::ack_message(ack.result_code))),
            Err(error) if error.is::<ProtocolError>() => Err(error),
            Err(_) => {
                self.diagnostics.last_error = None;
                self.close();
                Ok(())
            }
        }
    }

    // The regular look at the bridge.

    pub fn poll(&mut self) {
        if let Err(error) = self.try_poll() {
            self.show_error(error.to_string());
        }
        let now = self.host.now();
        let hurry = self.active_transition().is_some_and(|transition| !transition.completed)
            || self.state == State::Transitioning;
        self.poll_at = self.poll_at.max(now + if hurry { TRANSITION_POLL_MS } else { POLL_MS });
    }

    fn try_poll(&mut self) -> Result<()> {
        let now = self.host.now();
        let status = match self.read_status() {
            Ok(Some(status)) => status,
            Ok(None) => {
                self.close();
                self.list_devices(now, 0);
                self.show_unavailable(now);
                return Ok(());
            }
            Err(error) => {
                self.list_devices(now, 0);
                self.note_disconnected();
                self.show_incompatible(None, error.message, now);
                return Ok(());
            }
        };
        self.list_devices(now, DEVICES_MAX_AGE_MS);
        if version(&status.firmware_version).is_none() || is_older(&status.firmware_version, MIN_FIRMWARE) {
            self.note_disconnected();
            let error = format!(
                "Firmware {} is too old for this companion app. Update the bridge firmware to {MIN_FIRMWARE} or newer.",
                status.firmware_version,
            );
            self.show_incompatible(Some(status), error, now);
            return Ok(());
        }

        let completed_persona = self.advance_transition(&status, now);
        if !status.controller_connected {
            self.stop_audio_haptics();
        }
        self.read_audio_status();
        self.notify(&status, now);

        let path = self.device.as_ref().map(|device| device.path().to_owned());
        let restarted = self.last_uptime.is_none_or(|uptime| status.uptime_seconds < uptime);
        if restarted || self.session_path != path {
            self.session_path.clone_from(&path);
            self.applied = false;
        }
        self.last_uptime = Some(status.uptime_seconds);
        if self.applied {
            self.follow_mic(status.mic_muted)?;
        }

        let transition = self.active_transition().filter(|transition| !transition.completed);
        (self.state, self.message) = match transition {
            Some(transition) => (State::Transitioning, self.transition_message(transition)),
            None => (State::Connected, "Companion firmware connected".into()),
        };
        self.battery_minutes_left = self.estimate_battery(&status, now);
        self.diagnostics = Diagnostics {
            hid_path: path,
            protocol_version: Some(status.protocol_version.clone()),
            uptime_seconds: Some(status.uptime_seconds),
            settings_revision: Some(status.settings_revision),
            last_ack: self.diagnostics.last_ack.take(),
            last_error: None,
            firmware_update_available: is_older(&status.firmware_version, BUNDLED_FIRMWARE).then(|| {
                FirmwareUpdate {
                    current_version: status.firmware_version.clone(),
                    available_version: BUNDLED_FIRMWARE,
                }
            }),
            last_poll_at: Some(now),
        };
        self.status = Some(status.clone());

        self.restore_output(&status, now);
        if completed_persona {
            self.stop_audio_haptics();
            self.update_audio_haptics()?;
        }
        self.sync_power_saving()?;
        self.sync_battery_warning(&status)?;
        if status.controller_connected {
            if !self.applied {
                match self.apply_settings(Expect::Changed) {
                    Ok(()) => {
                        self.applied = true;
                        self.update_audio_haptics()?;
                    }
                    Err(error) => self.show_error(error.to_string()),
                }
            } else if self.haptics == HapticsState::Off && now >= self.haptics_retry_at {
                self.update_audio_haptics()?;
            }
        }
        self.poll_shortcut();
        Ok(())
    }

    fn list_devices(&mut self, now: u64, max_age_ms: u64) {
        if self.devices_at.is_none_or(|at| now - at >= max_age_ms) {
            self.devices = self.host.hid_devices();
            self.devices_at = Some(now);
        }
    }

    fn show_incompatible(&mut self, status: Option<BridgeStatus>, error: String, now: u64) {
        self.state = State::Incompatible;
        self.message = FIRMWARE_MESSAGE.into();
        self.battery_minutes_left = None;
        self.diagnostics = Diagnostics {
            hid_path: self.device.as_ref().map(|device| device.path().to_owned()),
            protocol_version: status.as_ref().map(|status| status.protocol_version.clone()),
            uptime_seconds: status.as_ref().map(|status| status.uptime_seconds),
            settings_revision: status.as_ref().map(|status| status.settings_revision),
            last_ack: status.as_ref().and_then(|_| self.diagnostics.last_ack.take()),
            last_error: Some(error),
            firmware_update_available: None,
            last_poll_at: Some(now),
        };
        self.status = status;
    }

    fn show_unavailable(&mut self, now: u64) {
        self.battery.update(None, now);
        if self.show_transition(now) {
            return;
        }
        self.session_path = None;
        self.last_uptime = None;
        self.applied = false;
        self.note_disconnected();
        (self.state, self.message) = if self.devices.iter().any(HidDevice::is_dualsense) {
            (State::NormalFirmware, "Companion firmware required".into())
        } else {
            (State::NoBridge, "No bridge detected".into())
        };
        self.status = None;
        self.battery_minutes_left = None;
        self.diagnostics = Diagnostics::default();
    }

    fn show_error(&mut self, message: String) {
        let now = self.host.now();
        if self.show_transition(now) {
            log::info!("During the switch to another controller: {message}");
            return;
        }
        if self.state != State::NoBridge {
            self.state = State::Error;
        }
        self.message.clone_from(&message);
        self.diagnostics.last_error = Some(message);
        self.diagnostics.firmware_update_available = None;
        self.diagnostics.last_poll_at = Some(now);
    }

    fn read_audio_status(&mut self) {
        let report = self.device.as_mut().and_then(|device| device.get(report_id::AUDIO_STATUS).ok());
        self.audio_status = report.and_then(|report| protocol::parse_audio_status(&report).ok());
    }

    /// The Mute button switched the microphone and its event was missed.
    fn follow_mic(&mut self, muted: bool) -> Result<()> {
        let settings = self.settings();
        if self.vdsd {
            if mic_live(settings) == muted {
                self.custom(json!({ "duplexMicEnabled": !muted, "micMuted": muted }))?;
                self.apply_mic_mute();
            }
        } else if settings.profile.duplex_mic_enabled && settings.profile.mic_muted != muted {
            self.custom(json!({ "micMuted": muted }))?;
        }
        Ok(())
    }

    fn estimate_battery(&mut self, status: &BridgeStatus, now: u64) -> Option<u32> {
        let on_battery = status.controller_connected && !is_charging(status);
        let reading = status.battery_percent.filter(|_| on_battery);
        if self.battery.update(reading, now)
            && let Err(error) = self.battery.learned().save(&self.user_data)
        {
            log::warn!("Saving the battery statistics failed: {error}");
        }
        self.battery.minutes_left(reading, now)
    }

    fn notify(&mut self, status: &BridgeStatus, now: u64) {
        let connected = status.controller_connected;
        let settings = self.store.get();
        if settings.notify_controller_connection && self.was_connected == Some(!connected) {
            let what = if connected { "Controller connected" } else { "Controller disconnected" };
            self.toasts.push(what.into());
        }
        self.was_connected = Some(connected);

        let low = status.battery_percent.filter(|percent| connected && *percent <= LOW_BATTERY);
        if let Some(percent) = low
            && settings.notify_low_battery
            && !self.low_battery_shown
        {
            self.toasts.push(format!("Controller battery low: {percent}%"));
        }
        self.low_battery_shown = low.is_some();

        let power_state = connected.then_some(status.raw_power_state);
        let finished = self.previous_power_state == Some(CHARGING) && power_state == Some(CHARGE_COMPLETE);
        if finished && settings.notify_charge_complete {
            self.toasts.push("Controller fully charged".into());
        }
        self.previous_power_state = power_state;

        let dbm = status.signal_strength_dbm.filter(|_| connected);
        if self.signal.update(dbm, now)
            && settings.notify_weak_signal
            && let Some(dbm) = dbm
        {
            self.toasts.push(format!(
                "Weak Bluetooth signal ({dbm} dBm). Haptics and audio may stutter: move the controller closer, or keep the Bluetooth adapter away from USB 3 ports."
            ));
        }
    }

    fn note_disconnected(&mut self) {
        if self.settings().notify_controller_connection && self.was_connected == Some(true) {
            self.toasts.push("Controller disconnected".into());
        }
        self.was_connected = Some(false);
        self.previous_power_state = None;
        self.low_battery_shown = false;
    }

    // Becoming another kind of controller: the bridge disappears and returns.

    fn active_transition(&self) -> Option<&ActiveTransition> {
        self.transition.as_ref().filter(|transition| self.host.now() < transition.until)
    }

    /// Returns whether the bridge just became the wanted controller.
    fn advance_transition(&mut self, status: &BridgeStatus, now: u64) -> bool {
        if self.active_transition().is_none() {
            self.transition = None;
        }
        let Some(transition) = &mut self.transition else { return false };
        if status.host_persona_mode != transition.shown.to || transition.completed {
            return false;
        }
        transition.completed = true;
        transition.until = now + RECONNECT_GRACE_MS;
        true
    }

    fn transition_message(&self, transition: &ActiveTransition) -> String {
        let name = persona_name(transition.shown.to);
        if transition.completed || self.host.now() >= transition.shown.deadline_at {
            format!("Please wait, reconnecting to {name} mode")
        } else {
            format!("Switching to {name} mode")
        }
    }

    /// Shows the switch in place of the lost connection. Returns whether
    /// there is one.
    fn show_transition(&mut self, now: u64) -> bool {
        let Some(message) = self.active_transition().map(|transition| self.transition_message(transition))
        else {
            return false;
        };
        self.state = State::Transitioning;
        self.message = message;
        self.diagnostics.last_error = None;
        self.diagnostics.last_poll_at = Some(now);
        self.poll_at = self.poll_at.min(now + TRANSITION_POLL_MS);
        true
    }

    fn restore_output(&mut self, status: &BridgeStatus, now: u64) {
        let switching = self.active_transition().is_some_and(|transition| !transition.completed);
        let Some(restore) = &mut self.output_restore else { return };
        if status.host_persona_mode != restore.persona || now < restore.next_at || switching {
            return;
        }
        if now >= restore.until {
            self.output_restore = None;
            return;
        }
        match self.host.set_output_to_bridge(restore.persona) {
            Err(error) => {
                log::info!("The audio output is not back yet: {error}");
                restore.next_at = now + OUTPUT_RESTORE_RETRY_MS;
            }
            Ok(()) => self.output_restore = None,
        }
    }

    // Haptics that follow the audio.

    fn audio_haptics_supported(&self) -> bool {
        let flags = self.status.as_ref().map(|status| &status.firmware_flags);
        flags.is_some_and(|flags| flags.audio_reactive_haptics_control)
    }

    fn audio_haptics_wanted(&self) -> bool {
        let settings = &self.settings().profile;
        settings.haptics_enabled && settings.audio_reactive_haptics_enabled
    }

    fn stop_audio_haptics(&mut self) {
        self.haptics = HapticsState::Off;
        self.haptics_retry_at = 0;
        self.host.set_audio_haptics(None);
    }

    fn update_audio_haptics(&mut self) -> Result<()> {
        let wanted = self.audio_haptics_wanted();
        let settings = &self.settings().profile;
        let haptics = AudioHaptics {
            source: settings.audio_reactive_haptics_source.clone(),
            gain_percent: settings.audio_reactive_haptics_gain_percent,
            bass_focus: settings.audio_reactive_haptics_bass_focus,
            response: settings.audio_reactive_haptics_response,
            attack: settings.audio_reactive_haptics_attack,
            release: settings.audio_reactive_haptics_release,
            persona: self.persona(),
        };
        let ready = self.device.is_some() && self.controller_connected() && self.audio_haptics_supported();
        if !wanted || !ready {
            let passed_through = self.haptics == HapticsState::PassedThrough;
            self.stop_audio_haptics();
            return if passed_through && ready { self.apply_audio_haptics(Expect::Accepted) } else { Ok(()) };
        }
        if self.host.now() < self.haptics_retry_at {
            return Ok(());
        }
        if self.haptics == HapticsState::Off {
            self.haptics = HapticsState::On;
        }
        self.host.set_audio_haptics(Some(haptics));
        Ok(())
    }

    pub fn audio_haptics_event(&mut self, event: AudioHapticsEvent) {
        let about_route = matches!(event, AudioHapticsEvent::Bypassed | AudioHapticsEvent::RouteChanged);
        if self.haptics == HapticsState::Off || about_route && !self.audio_haptics_wanted() {
            return;
        }
        let was_passed_through = self.haptics == HapticsState::PassedThrough;
        match event {
            AudioHapticsEvent::Playing => self.haptics = HapticsState::On,
            AudioHapticsEvent::Bypassed => self.haptics = HapticsState::PassedThrough,
            AudioHapticsEvent::RouteChanged => {
                self.haptics_retry_at = 0;
                self.host.set_audio_haptics(None);
                if let Err(error) = self.update_audio_haptics() {
                    log::warn!("Restarting the audio haptics failed: {error}");
                }
                return;
            }
            AudioHapticsEvent::Stopped(reason) => {
                let retry_ms = if was_passed_through { HAPTICS_BYPASS_RETRY_MS } else { HAPTICS_RETRY_MS };
                log::info!("Audio haptics: {reason} Trying again in {retry_ms} ms.");
                self.haptics = HapticsState::Off;
                self.haptics_retry_at = self.host.now() + retry_ms;
                self.host.set_audio_haptics(None);
            }
        }
        if was_passed_through != (self.haptics == HapticsState::PassedThrough)
            && let Err(error) = self.apply_audio_haptics(Expect::Accepted)
        {
            log::warn!("Setting up the audio haptics failed: {error}");
        }
    }

    fn audio_haptics_command(&self, settings: &Settings) -> (u16, [u8; 7]) {
        let settings = &settings.profile;
        let on = settings.haptics_enabled && settings.audio_reactive_haptics_enabled;
        let replace = settings.audio_reactive_haptics_mode == HapticsMode::Replace;
        // The high bit also silences the classic rumble.
        let mode = u8::from(replace) | if on && replace { 0x80 } else { 0 };
        let [gain_low, gain_high] = settings.audio_reactive_haptics_gain_percent.min(200).to_le_bytes();
        let payload = [
            mode,
            gain_low,
            gain_high,
            match settings.audio_reactive_haptics_bass_focus {
                BassFocus::Deep => 0,
                BassFocus::Balanced => 1,
                BassFocus::Punchy => 2,
                BassFocus::Wide => 3,
            },
            match settings.audio_reactive_haptics_response {
                HapticsResponse::Subtle => 0,
                HapticsResponse::Balanced => 1,
                HapticsResponse::Strong => 2,
            },
            match settings.audio_reactive_haptics_attack {
                HapticsAttack::Soft => 0,
                HapticsAttack::Balanced => 1,
                HapticsAttack::Fast => 2,
                HapticsAttack::Sharp => 3,
            },
            match settings.audio_reactive_haptics_release {
                HapticsRelease::Tight => 0,
                HapticsRelease::Balanced => 1,
                HapticsRelease::Smooth => 2,
                HapticsRelease::Long => 3,
            },
        ];
        (u16::from(on && self.haptics == HapticsState::PassedThrough), payload)
    }

    fn apply_audio_haptics(&mut self, expect: Expect) -> Result<()> {
        if !self.audio_haptics_supported() {
            return Ok(());
        }
        let (value, payload) = self.audio_haptics_command(self.settings());
        self.send_with(Command::SetAudioReactiveHaptics, value, &payload, expect)
    }

    // Applying the settings.

    fn power_saving_now(&self) -> bool {
        self.settings().profile.controller_power_saving_enabled
            && self.audio_status.as_ref().is_some_and(|audio| audio.headset_plugged)
    }

    fn capped(&self, value: u16) -> u16 {
        if self.power_saving_now() { value.min(POWER_SAVING_CAP) } else { value }
    }

    fn haptics_gain(&self, settings: &Settings) -> u16 {
        let gain = settings.profile.haptics_gain_percent.min(feedback_gain_max(settings));
        if settings.profile.haptics_enabled { self.capped(gain) } else { 0 }
    }

    fn rumble_gain(&self, settings: &Settings) -> u16 {
        let gain = settings.profile.classic_rumble_gain_percent.min(feedback_gain_max(settings));
        if settings.profile.classic_rumble_enabled { self.capped(gain) } else { 0 }
    }

    fn trigger_intensity(&self, settings: &Settings) -> u16 {
        let intensity = settings.profile.trigger_effect_intensity_percent;
        if settings.profile.adaptive_triggers_enabled { self.capped(intensity) } else { 0 }
    }

    fn brightness(&self, settings: &Settings) -> u16 {
        let brightness = settings.profile.lightbar_brightness_percent;
        if settings.profile.lightbar_enabled { self.capped(brightness) } else { 0 }
    }

    /// 0 lets vdsd choose the length.
    fn haptics_buffer(&self, settings: &Settings) -> u16 {
        if self.vdsd && settings.haptics_buffer_auto { 0 } else { settings.haptics_buffer_length }
    }

    fn sync_power_saving(&mut self) -> Result<()> {
        let active = self.power_saving_now();
        let previous = self.power_saving.replace(active);
        if previous == Some(!active) && self.state == State::Connected {
            self.apply_power_saving()?;
        }
        Ok(())
    }

    /// Everything that power saving caps.
    fn apply_power_saving(&mut self) -> Result<()> {
        let settings = self.settings().clone();
        self.send(Command::SetHapticsGain, self.haptics_gain(&settings), Expect::Changed)?;
        self.send(Command::SetClassicRumbleGain, self.rumble_gain(&settings), Expect::Changed)?;
        self.send(Command::SetTriggerEffectIntensity, self.trigger_intensity(&settings), Expect::Changed)?;
        self.apply_audio_haptics(Expect::Changed)?;
        self.apply_lightbar(Expect::Changed)
    }

    /// Compares with what the controller shows, so that the warning returns
    /// after something else changed the lightbar.
    fn sync_battery_warning(&mut self, status: &BridgeStatus) -> Result<()> {
        if let Some(warning) = battery_warning(status, self.settings()) {
            let color = &status.lightbar_color;
            let shown = status.lightbar_override_enabled
                && [color.red, color.green, color.blue] == warning
                && color.brightness_percent > 0;
            return if shown { Ok(()) } else { self.show_battery_warning(warning, Expect::Changed) };
        }
        if std::mem::take(&mut self.battery_warning_shown) && status.controller_connected {
            self.apply_lightbar(Expect::Changed)?;
        }
        Ok(())
    }

    fn show_battery_warning(&mut self, color: [u8; 3], expect: Expect) -> Result<()> {
        self.battery_warning_shown = true;
        self.send_with(Command::SetLightbarColor, WARNING_BRIGHTNESS, &color, expect)?;
        self.send(Command::SetLightbarOverride, 1u16, expect)
    }

    fn apply_lightbar(&mut self, expect: Expect) -> Result<()> {
        let settings = self.settings();
        if let Some(warning) = self.status.as_ref().and_then(|status| battery_warning(status, settings)) {
            return self.show_battery_warning(warning, expect);
        }
        let light = &settings.profile;
        let color = if light.lightbar_enabled { rgb(&light.lightbar_color) } else { [0; 3] };
        let keep = !light.lightbar_enabled || light.lightbar_override_enabled;
        self.send_with(Command::SetLightbarColor, self.brightness(settings), &color, expect)?;
        self.send(Command::SetLightbarOverride, keep, expect)
    }

    fn apply_mute_button(&mut self, expect: Expect) -> Result<()> {
        let mute = &self.settings().profile;
        let chord_starter =
            mute.mute_button_mode == MuteButtonMode::Keyboard && mute.mute_keyboard_chord_starter_enabled;
        let options = mute_key_options(mute.mute_keyboard_modifiers, mute.mute_keyboard_behavior, chord_starter);
        let payload = [mute.mute_keyboard_usage as u8, options];
        self.send_with(Command::SetMuteButtonAction, mute.mute_button_mode as u16, &payload, expect)
    }

    fn apply_button_remap(&mut self) -> Result<()> {
        self.apply_button_remap_with(Expect::Changed)
    }

    fn apply_button_remap_with(&mut self, expect: Expect) -> Result<()> {
        let payload: Vec<u8> = self.settings().button_remapping_draft.values().map(|target| *target as u8).collect();
        self.send_with(Command::SetButtonRemap, 0, &payload, expect)
    }

    fn apply_chords(&mut self) -> Result<()> {
        let chords: Vec<_> = self.settings().chord_assignments.iter()
            .map(|chord| (chord.starter, chord.button)).collect();
        let payload = protocol::chord_bindings(&chords);
        self.send_with(Command::SetChordBindings, chords.len() as u16, &payload, Expect::Any)
    }

    fn apply_mic_mute(&mut self) {
        if self.vdsd {
            let muted = !mic_live(self.settings());
            self.host.set_mic_muted(muted);
        }
    }

    fn set_speaker_volume_now(&mut self, percent: u16, expect: Expect) -> Result<()> {
        self.send(Command::SetSpeakerVolume, percent, expect)?;
        if let Some(status) = &mut self.status {
            status.speaker_volume_percent = percent;
        }
        Ok(())
    }

    fn apply_settings(&mut self, expect: Expect) -> Result<()> {
        use Command::*;
        let settings = self.settings().clone();
        let profile = &settings.profile;
        self.apply_lightbar(expect)?;
        self.apply_mute_button(expect)?;
        self.send(SetHapticsGain, self.haptics_gain(&settings), expect)?;
        self.send(SetHapticsBufferLength, self.haptics_buffer(&settings), expect)?;
        self.apply_audio_haptics(expect)?;
        if self.applied {
            self.update_audio_haptics()?;
        }
        self.send(SetClassicRumbleGain, self.rumble_gain(&settings), expect)?;
        self.send(SetClassicRumbleV1, profile.classic_rumble_v1_enabled, expect)?;
        self.send(SetTriggerEffectIntensity, self.trigger_intensity(&settings), expect)?;
        if !profile.adaptive_triggers_enabled {
            self.send(ResetAdaptiveTriggers, 0u16, Expect::Any)?;
        }
        self.send(SetSpeakerGain, settings.speaker_gain_level, expect)?;
        let volume = if profile.speaker_enabled { profile.speaker_volume_percent } else { 0 };
        self.set_speaker_volume_now(volume, expect)?;
        self.send(SetDuplexEnabled, profile.duplex_mic_enabled, expect)?;
        self.send(SetMicVolume, profile.mic_volume_percent, expect)?;
        self.send(SetMicMute, profile.mic_muted, expect)?;
        self.apply_mic_mute();
        self.mic_mute_at = Some(self.host.now() + MIC_MUTE_AGAIN_MS);
        self.send(SetLedEnabled, settings.led_enabled, expect)?;
        self.send(SetPlayerLedEnabled, settings.player_led_enabled, expect)?;
        if !cfg!(windows) {
            self.send(SetTouchpadPointer, settings.touchpad_mouse_enabled, Expect::Any)?;
        }
        self.send(SetIdleDisconnectEnabled, settings.idle_disconnect_enabled, expect)?;
        self.send(SetIdleDisconnectTimeout, settings.idle_disconnect_timeout_minutes, expect)?;
        self.send(SetUsbSuspendDisconnectEnabled, settings.usb_suspend_disconnect_enabled, expect)?;
        self.send(SetSleepKeybindEnabled, profile.sleep_keybind_enabled, expect)?;
        self.send(SetSpeakerVolumeShortcutEnabled, profile.speaker_volume_shortcut_enabled, expect)?;
        if self.vdsd {
            let commands: [(Command, u16); 5] = [
                (SetProfileShortcutEnabled, settings.profile_shortcut_enabled.into()),
                (SetMuteLedEnabled, settings.mute_led_enabled.into()),
                (SetMicProcessing, settings.mic_processing.into()),
                (SetMicSpeakerGain, settings.mic_speaker_gain_level.into()),
                (SetSpeakerBoost, settings.speaker_boost_db.into()),
            ];
            for (command, value) in commands {
                // An older vdsd does not know them all.
                if let Err(error) = self.send(command, value, expect) {
                    log::info!("{command:?}: {error}");
                }
            }
        }
        self.apply_button_remap_with(expect)?;
        self.apply_chords()?;
        self.send(SetPollingRateMode, profile.polling_rate_mode as u16, expect)?;
        // vdsd on Windows only has the DualSense.
        let supported = self.status.as_ref().map(|status| &status.supported_host_persona_modes);
        let persona = match supported {
            Some(modes) if !modes.contains(&profile.host_persona_mode) => HostPersonaMode::default(),
            _ => profile.host_persona_mode,
        };
        self.send(SetHostPersona, persona as u16, expect)
    }

    // Shortcuts on the controller.

    /// Returns whether there was one.
    pub fn poll_shortcut(&mut self) -> bool {
        let now = self.host.now();
        self.shortcut_poll_at = now + SHORTCUT_POLL_MS;
        let Some(device) = &mut self.device else { return false };
        // Shortcuts are optional: a failure says nothing about the bridge.
        let Ok(report) = device.get(report_id::INPUT) else {
            self.shortcut_poll_at = now + SHORTCUT_RETRY_MS;
            return false;
        };
        let event = match report.as_slice() {
            [report_id::INPUT, event, ..] | [event, ..] => *event,
            [] => 0,
        };
        if event == 0 {
            return false;
        }
        if let Err(error) = self.shortcut(event) {
            log::warn!("The controller's shortcut 0x{event:02x} failed: {error}");
        }
        true
    }

    fn shortcut(&mut self, event: u8) -> Result<()> {
        use shortcut_event::*;
        let settings = self.settings();
        let chord = event.checked_sub(CHORD_BASE).map(usize::from).filter(|slot| *slot < MAX_CHORDS);
        if let Some(slot) = chord {
            let assignment = settings.chord_assignments.get(slot);
            let function = assignment.and_then(|assignment| {
                settings.chord_functions.iter().find(|function| function.id == assignment.function_id)
            });
            return function.cloned().map_or(Ok(()), |function| self.run_chord(function));
        }
        let volume_keys = settings.profile.speaker_volume_shortcut_enabled;
        match event {
            CONTROLLER_VOLUME_DOWN if volume_keys => self.step_speaker(-10),
            CONTROLLER_VOLUME_UP if volume_keys => self.step_speaker(10),
            SLEEP_CONTROLLER if settings.profile.sleep_keybind_enabled => self.sleep_controller(),
            MIC_MUTE_ON | MIC_MUTE_OFF => self.mic_button(event == MIC_MUTE_ON),
            PROFILE_PREVIOUS | PROFILE_NEXT if settings.profile_shortcut_enabled => {
                self.cycle_profile(event == PROFILE_NEXT)
            }
            _ => Ok(()),
        }
    }

    /// The Mute button already switched the microphone.
    fn mic_button(&mut self, muted: bool) -> Result<()> {
        let settings = &self.settings().profile;
        if self.vdsd {
            self.custom(json!({ "duplexMicEnabled": !muted, "micMuted": muted }))?;
            self.apply_mic_mute();
        } else if settings.duplex_mic_enabled && settings.mute_button_mode == MuteButtonMode::Normal {
            self.custom(json!({ "micMuted": muted }))?;
        } else {
            return Ok(());
        }
        if let Some(status) = &mut self.status {
            status.mic_muted = muted;
        }
        Ok(())
    }

    /// Goes through the user's profiles.
    fn cycle_profile(&mut self, forward: bool) -> Result<()> {
        let settings = self.settings();
        let profiles: Vec<_> = settings.controller_profiles.iter().filter(|profile| profile.is_users()).collect();
        if profiles.len() < 2 {
            return Ok(());
        }
        let last = profiles.len() - 1;
        let current = profiles.iter().position(|profile| profile.id == settings.selected_controller_profile_id);
        let next = match (current, forward) {
            (Some(index), true) if index < last => index + 1,
            (Some(index), false) if index > 0 => index - 1,
            (_, true) => 0,
            (_, false) => last,
        };
        let (id, name) = (profiles[next].id.clone(), profiles[next].name.clone());
        self.select_controller_profile(&id)?;
        self.toasts.push(format!("Profile: {name}"));
        Ok(())
    }

    fn run_chord(&mut self, function: ChordFunction) -> Result<()> {
        let (action, step) = match function.kind {
            ChordKind::Keyboard { keys } => {
                let codes: Option<Vec<u8>> = keys.iter().map(|key| keys::code(key)).collect();
                match codes.filter(|codes| !codes.is_empty()) {
                    Some(codes) => self.host.press_keys(codes),
                    None => log::warn!("The chord {:?} has an unknown key: {}", function.name, keys.join("+")),
                }
                return Ok(());
            }
            ChordKind::Media { action } => {
                self.host.press_keys(vec![keys::media_code(action)]);
                return Ok(());
            }
            ChordKind::ControllerSetting { action, step_percent } => (action, step_percent as i32),
        };
        use SettingAction::*;
        let settings = &self.settings().profile;
        match action {
            ToggleAudioHaptics => {
                let enabled = !settings.audio_reactive_haptics_enabled;
                self.set_audio_haptics_config(&json!({ "enabled": enabled }))
            }
            ToggleLightbarOverride => self.set_lightbar_override_enabled(!settings.lightbar_override_enabled),
            ToggleMicMute if self.vdsd => self.set_mic_enabled(!mic_live(self.settings())),
            ToggleMicMute if settings.duplex_mic_enabled => self.set_mic_mute(!settings.mic_muted),
            ToggleMicMute => Ok(()),
            SleepController => self.sleep_controller(),
            PersonaDualsense => self.set_persona(HostPersonaMode::DualSense),
            PersonaDs4 => self.set_persona(HostPersonaMode::Ds4),
            PersonaXbox => self.set_persona(HostPersonaMode::Xbox),
            SpeakerDown => self.step_speaker(-step),
            SpeakerUp => self.step_speaker(step),
            MicDown => self.step_mic(-step),
            MicUp => self.step_mic(step),
            HapticsDown => self.step_haptics(-step),
            HapticsUp => self.step_haptics(step),
            RumbleDown => self.step_rumble(-step),
            RumbleUp => self.step_rumble(step),
            TriggersDown => self.step_triggers(-step),
            TriggersUp => self.step_triggers(step),
            LightingDown => self.step_brightness(-step),
            LightingUp => self.step_brightness(step),
        }
    }
}

/// Which triggers a test is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    #[default]
    Both,
    L2,
    R2,
}

impl<H: Host> Sink for Bridge<H> {
    fn apply(&mut self, effect: &Effect, trigger: Trigger) -> Result<()> {
        let target = match trigger {
            Trigger::L2 => 1 << 8,
            Trigger::R2 => 2 << 8,
        };
        // The older command knows these; every other effect needs vdsd.
        let classic = match *effect {
            Effect::Feedback { start_percent, force_percent } => Some((0, [start_percent, 0, force_percent])),
            Effect::Weapon { start_percent, wall_percent, force_percent } => {
                Some((1, [start_percent, wall_percent, force_percent]))
            }
            Effect::Vibration { start_percent, force_percent, frequency_hz: None } => {
                Some((2, [start_percent, 0, force_percent]))
            }
            _ => None,
        };
        if let Some((mode, payload)) = classic {
            return self.send_with(Command::ApplyAdaptiveTriggerEffect, mode | target, &payload, Expect::Any);
        }
        let (mode, payload) = match effect {
            Effect::Vibration { start_percent, force_percent, frequency_hz } => {
                (2, vec![*start_percent, 0, *force_percent, frequency_hz.unwrap_or(0)])
            }
            Effect::MultiFeedback { zones } => (4, zones.to_vec()),
            Effect::Slope { start_percent, end_percent, start_force_percent, end_force_percent } => {
                (5, vec![*start_percent, *end_percent, *start_force_percent, *end_force_percent])
            }
            Effect::MultiVibration { frequency_hz, zones } => (6, [&[*frequency_hz], &zones[..]].concat()),
            Effect::Off | Effect::Feedback { .. } | Effect::Weapon { .. } => (3, vec![]),
        };
        self.send_with(Command::ApplyAdaptiveTriggerEffectV2, mode | target, &payload, Expect::Any)
    }

    fn reset(&mut self) -> Result<()> {
        self.send(Command::ResetAdaptiveTriggers, 0u16, Expect::Any)
    }
}

impl<H: Host> Service for Bridge<H> {
    fn selections(&self) -> Selections {
        Selections {
            controller_profile_id: self.settings().selected_controller_profile_id.clone(),
            button_remapping_profile_id: self.settings().selected_button_remapping_profile_id.clone(),
        }
    }

    fn has_game_settings(&self, trigger_profile_id: &str) -> bool {
        self.has_profile(&game_settings_id(trigger_profile_id))
    }

    fn linked_profile(&self, trigger_profile_id: &str) -> Option<String> {
        self.settings().game_profile_links.get(trigger_profile_id).filter(|id| self.has_profile(id)).cloned()
    }

    fn ensure_game_settings(&mut self, trigger_profile_id: &str, name: &str) -> Result<()> {
        let id = game_settings_id(trigger_profile_id);
        self.store.ensure_controller_profile(&id, name)?;
        self.store.ensure_remapping_profile(&id, name)?;
        Ok(())
    }

    fn select_controller_profile(&mut self, id: &str) -> Result<()> {
        Bridge::select_controller_profile(self, id)
    }

    fn select_remapping_profile(&mut self, id: &str) -> Result<()> {
        Bridge::select_remapping_profile(self, id)
    }
}

impl<H: Host> Bridge<H> {
    fn has_profile(&self, id: &str) -> bool {
        self.settings().controller_profiles.iter().any(|profile| profile.id == id)
    }

    fn is_users_profile(&self, id: &str) -> bool {
        !is_game_settings_id(id) && self.has_profile(id)
    }
}
