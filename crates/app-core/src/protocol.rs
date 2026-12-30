// SPDX-License-Identifier: AGPL-3.0-only
//! The 64-byte reports between the app and vdsd or a Pico bridge.

use serde::{Deserialize, Serialize};

pub const REPORT_LENGTH: usize = 64;
const MAGIC: [u8; 4] = *b"DS5B";
pub const PROTOCOL_MAJOR: u8 = 1;
pub const PROTOCOL_MINOR: u8 = 16;

pub type Report = [u8; REPORT_LENGTH];

pub mod report_id {
    pub const STATUS: u8 = 0x01;
    pub const COMMAND: u8 = 0x02;
    pub const ACK: u8 = 0x03;
    pub const INPUT: u8 = 0x04;
    pub const AUDIO_DEBUG: u8 = 0x05;
    pub const AUDIO_STATS: u8 = 0x06;
    pub const AUDIO_STATUS: u8 = 0x08;
    pub const TRIGGER_TRACE: u8 = 0x09;
    pub const FEEDBACK_TRACE: u8 = 0x0a;
}

/// Events in the INPUT report.
pub mod shortcut_event {
    pub const CONTROLLER_VOLUME_DOWN: u8 = 0x01;
    pub const CONTROLLER_VOLUME_UP: u8 = 0x02;
    pub const SLEEP_CONTROLLER: u8 = 0x03;
    pub const MIC_MUTE_ON: u8 = 0x04;
    pub const MIC_MUTE_OFF: u8 = 0x05;
    /// PS + D-pad left and right (vdsd only).
    pub const PROFILE_PREVIOUS: u8 = 0x06;
    pub const PROFILE_NEXT: u8 = 0x07;
    /// First of the chord assignments' events.
    pub const CHORD_BASE: u8 = 0x20;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Command {
    SetHapticsGain = 0x01,
    SetLedEnabled = 0x02,
    SetIdleDisconnectEnabled = 0x03,
    TestHaptics = 0x04,
    RestoreDefaults = 0x05,
    SetSpeakerVolume = 0x07,
    SetLightbarColor = 0x08,
    SetLightbarOverride = 0x09,
    SetMuteButtonAction = 0x0a,
    SetHapticsBufferLength = 0x0b,
    SetTriggerEffectIntensity = 0x0c,
    TestAdaptiveTriggers = 0x0d,
    ResetAdaptiveTriggers = 0x0e,
    SetUsbSuspendDisconnectEnabled = 0x0f,
    SetSleepKeybindEnabled = 0x10,
    SleepController = 0x11,
    SetPollingRateMode = 0x12,
    SetClassicRumbleGain = 0x13,
    TestClassicRumble = 0x14,
    SetDuplexEnabled = 0x19,
    SetMicVolume = 0x1a,
    SetMicMute = 0x1b,
    SetIdleDisconnectTimeout = 0x1c,
    SetSpeakerVolumeShortcutEnabled = 0x1d,
    SetButtonRemap = 0x1e,
    PreviewAdaptiveTriggerEffect = 0x1f,
    ApplyAdaptiveTriggerEffect = 0x20,
    SetHostPersona = 0x21,
    SetAudioReactiveHaptics = 0x22,
    SetChordBindings = 0x23,
    SetPlayerLedEnabled = 0x24,
    SetClassicRumbleV1 = 0x25,
    SetSpeakerGain = 0x32,
    EnterBootloader = 0x33,
    // vdsd only, from here on.
    SetTouchpadPointer = 0x40,
    ApplyAdaptiveTriggerEffectV2 = 0x41,
    SetProfileShortcutEnabled = 0x42,
    SetMuteLedEnabled = 0x43,
    SetMicProcessing = 0x44,
    SetMicSpeakerGain = 0x45,
    SetSpeakerBoost = 0x46,
}

/// Results in the ACK report.
pub mod ack {
    pub const OK: u8 = 0;
    pub const BAD_MAGIC: u8 = 1;
    pub const BAD_VERSION: u8 = 2;
    pub const BAD_LENGTH: u8 = 3;
    pub const INVALID_VALUE: u8 = 4;
    pub const UNKNOWN_COMMAND: u8 = 5;
    pub const NOT_CONNECTED: u8 = 6;
    pub const BUSY: u8 = 7;
}

pub fn ack_name(result: u8) -> String {
    match result {
        ack::OK => "OK",
        ack::BAD_MAGIC => "ERR_BAD_MAGIC",
        ack::BAD_VERSION => "ERR_BAD_VERSION",
        ack::BAD_LENGTH => "ERR_BAD_LENGTH",
        ack::INVALID_VALUE => "ERR_INVALID_VALUE",
        ack::UNKNOWN_COMMAND => "ERR_UNKNOWN_COMMAND",
        ack::NOT_CONNECTED => "ERR_NOT_CONNECTED",
        ack::BUSY => "ERR_BUSY",
        _ => return format!("UNKNOWN_{result}"),
    }
    .into()
}

pub fn ack_message(result: u8) -> String {
    match result {
        ack::OK => "OK",
        ack::NOT_CONNECTED => "Controller not connected",
        ack::BUSY => "Test is busy",
        ack::INVALID_VALUE => "Invalid value",
        ack::BAD_VERSION => "Firmware protocol mismatch",
        ack::BAD_MAGIC => "bad magic",
        ack::BAD_LENGTH => "bad length",
        ack::UNKNOWN_COMMAND => "unknown command",
        _ => return format!("unknown {result}"),
    }
    .into()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostPersonaMode {
    #[default]
    DualSense,
    Xbox,
    Ds4,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PollingRateMode {
    #[serde(rename = "250")]
    Hz250,
    #[serde(rename = "500")]
    Hz500,
    #[default]
    #[serde(rename = "1000")]
    Hz1000,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MuteButtonMode {
    #[default]
    Normal,
    Keyboard,
    Quiet,
    Chord,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MuteKeyboardBehavior {
    #[default]
    Tap,
    Hold,
}

pub const MUTE_KEYBOARD_HOLD_FLAG: u8 = 0x80;
pub const MUTE_KEYBOARD_CHORD_STARTER_FLAG: u8 = 0x10;
pub const MUTE_KEYBOARD_MODIFIER_MASK: u8 = 0x0f;

/// Buttons that can be remapped, in the order the protocol numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum RemapButton {
    L2,
    L1,
    Create,
    DpadUp,
    DpadLeft,
    DpadDown,
    DpadRight,
    L3,
    R2,
    R1,
    Options,
    Triangle,
    Circle,
    Cross,
    Square,
    R3,
    Lb,
    Rb,
    Lfn,
    Rfn,
    Ps,
}

impl RemapButton {
    pub const ALL: [Self; 21] = [
        Self::L2, Self::L1, Self::Create, Self::DpadUp, Self::DpadLeft, Self::DpadDown,
        Self::DpadRight, Self::L3, Self::R2, Self::R1, Self::Options, Self::Triangle,
        Self::Circle, Self::Cross, Self::Square, Self::R3, Self::Lb, Self::Rb, Self::Lfn,
        Self::Rfn, Self::Ps,
    ];

    /// Whether a chord may end on this button.
    pub fn chord_assignable(self) -> bool {
        !matches!(self, Self::Lfn | Self::Rfn | Self::Ps)
    }
}

/// Held first in a chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum ChordStarter {
    Ps = 1,
    Lfn,
    Rfn,
    Mute,
}

/// The controller itself uses the other starters with the face buttons.
pub fn chord_allowed(starter: ChordStarter, button: RemapButton) -> bool {
    use RemapButton::*;
    starter == ChordStarter::Ps || !matches!(button, Triangle | Circle | Cross | Square)
}

pub const MAX_CHORDS: usize = 16;

/// Payload of SET_CHORD_BINDINGS: [event, starter, button] each.
pub fn chord_bindings(chords: &[(ChordStarter, RemapButton)]) -> Vec<u8> {
    let chords = chords.iter().take(MAX_CHORDS).enumerate();
    chords
        .flat_map(|(i, (starter, button))| {
            [shortcut_event::CHORD_BASE + i as u8, *starter as u8, *button as u8]
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ControllerType {
    Unknown,
    #[serde(rename = "dualsense")]
    DualSense,
    #[serde(rename = "dualsense-edge")]
    DualSenseEdge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LightbarColor {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub brightness_percent: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostAudio {
    pub usb_host_speaker_volume_percent: u8,
    pub usb_host_mic_volume_percent: u8,
    pub usb_host_speaker_mute: bool,
    pub usb_host_mic_mute: bool,
    pub last_host_output_length: u8,
    pub last_host_output_report_id: u8,
    pub last_host_output_count: u16,
}

/// What the bridge supports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareFlags {
    pub companion: bool,
    pub dse: bool,
    pub speaker_volume_control: bool,
    pub lightbar_control: bool,
    pub lightbar_override_control: bool,
    pub mute_button_actions: bool,
    pub haptics_buffer_length_control: bool,
    pub adaptive_triggers_control: bool,
    pub usb_suspend_disconnect_control: bool,
    pub sleep_controller_control: bool,
    pub polling_rate_control: bool,
    pub host_persona_control: bool,
    pub audio_reactive_haptics_control: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeStatus {
    pub controller_connected: bool,
    pub controller_type: ControllerType,
    pub battery_percent: Option<u8>,
    pub raw_power_state: u8,
    pub audio_recent: bool,
    pub haptics_ready: bool,
    pub haptics_gain_percent: u16,
    pub speaker_volume_percent: u16,
    pub speaker_gain_level: u8,
    pub lightbar_color: LightbarColor,
    pub lightbar_override_enabled: bool,
    pub mic_muted: bool,
    pub mute_button_mode: MuteButtonMode,
    pub mute_keyboard_usage: u8,
    pub mute_keyboard_modifiers: u8,
    pub mute_keyboard_behavior: MuteKeyboardBehavior,
    pub mute_keyboard_chord_starter_enabled: bool,
    pub quiet_mode_enabled: bool,
    pub audio_debug: HostAudio,
    pub led_enabled: bool,
    pub idle_disconnect_enabled: bool,
    pub idle_disconnect_timeout_minutes: u16,
    pub signal_strength_dbm: Option<i8>,
    pub usb_suspend_disconnect_enabled: bool,
    pub sleep_keybind_enabled: bool,
    pub settings_revision: u16,
    pub last_command_result: u8,
    pub test_haptics_busy: bool,
    pub test_haptics_cooldown: bool,
    pub host_output_recent: bool,
    pub adaptive_trigger_output_recent: bool,
    pub test_adaptive_triggers_busy: bool,
    pub uptime_seconds: u32,
    pub firmware_version: String,
    pub firmware_flags: FirmwareFlags,
    pub host_persona_mode: HostPersonaMode,
    pub supported_host_persona_modes: Vec<HostPersonaMode>,
    pub protocol_version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeAck {
    pub command_id: u8,
    pub command_sequence: u8,
    pub result_code: u8,
    pub detail_code: u8,
    pub settings_revision: u16,
    pub uptime_seconds: u32,
    pub protocol_version: String,
}

/// Records of a trace report from a Pico bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trace<T> {
    pub latest_sequence: u32,
    pub dropped_count: u16,
    pub events: Vec<T>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDebugEvent {
    pub sequence: u32,
    pub time_us: u32,
    pub event_code: u8,
    pub args: [u8; 5],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerTraceEvent {
    pub sequence: u16,
    pub time_ms: u32,
    pub stage: u8,
    pub report_id: u8,
    pub length: u8,
    pub sequence_tag: u8,
    pub flag0: u8,
    pub flag1: u8,
    pub flag2: u8,
    pub motor_power: u8,
    pub decision: u8,
    pub right_trigger: [u8; 11],
    pub left_trigger: [u8; 11],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeedbackTraceEvent {
    pub sequence: u16,
    pub time_ms: u32,
    pub stage: u8,
    pub report_id: u8,
    pub length: u8,
    pub sequence_tag: u8,
    pub decision: u8,
    pub flag0: u8,
    pub flag1: u8,
    pub flag2: u8,
    pub motor_right: u8,
    pub motor_left: u8,
    pub haptic_peak: u8,
    pub haptic_mean: u8,
    pub haptic_non_zero: u8,
    pub detail0: u8,
    pub detail1: u8,
    pub detail2: u8,
    pub detail3: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDebugStats {
    pub stats_version: u8,
    pub usb_audio_gap_max_us: u32,
    pub usb_audio_gap_over1500_count: u32,
    pub opus_encode_max_us: u32,
    pub opus_encode_over_budget_count: u32,
    #[serde(rename = "audio0x36EnqueueToSendMaxUs")]
    pub enqueue_to_send_max_us: u32,
    #[serde(rename = "audio0x36SendGapMaxUs")]
    pub send_gap_max_us: u32,
    #[serde(rename = "audio0x36LateCountOver12000Us")]
    pub late_count_over_12000_us: u32,
    #[serde(rename = "audio0x36DropOldestCount")]
    pub drop_oldest_count: u32,
    pub audio_generation_drop_count: u32,
    pub non_audio_reports_between_audio_max: u32,
    pub bt_audio_queue_depth_max: u32,
    #[serde(rename = "audio0x36EnqueuedCount")]
    pub enqueued_count: u32,
    #[serde(rename = "audio0x36SentCount")]
    pub sent_count: u32,
    pub critical_starving_audio_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStatus {
    pub duplex_requested: bool,
    pub duplex_active: bool,
    pub controller_state_ready: bool,
    pub headset_plugged: bool,
    pub headset_audio_route: bool,
    pub mic_packets_received: u32,
    pub mic_packets_dropped: u32,
    pub mic_decode_success: u32,
    pub mic_decode_fail: u32,
    pub mic_usb_write_success: u32,
    pub mic_usb_write_short: u32,
    pub mic_usb_conceal_count: u32,
    pub mic_plc_count: u32,
    pub mic_last_decoded_samples: u16,
    pub mic_last_written_bytes: u16,
    pub mic_peak_permille: u16,
    pub mic_usb_streaming: bool,
    pub protocol_version: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorCode {
    BadLength,
    BadReportId,
    BadMagic,
    BadVersion,
    BadRecord,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError {
    pub code: ErrorCode,
    pub message: String,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProtocolError {}

type Result<T> = std::result::Result<T, ProtocolError>;

fn error<T>(code: ErrorCode, message: impl Into<String>) -> Result<T> {
    Err(ProtocolError { code, message: message.into() })
}

/// A report whose length, ID and magic were checked.
struct Reader<'a>(&'a Report);

impl Reader<'_> {
    fn u8(&self, at: usize) -> u8 {
        self.0[at]
    }
    fn u16(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.0[at], self.0[at + 1]])
    }
    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| self.0[at + i]))
    }
    fn is_one(&self, at: usize) -> bool {
        self.0[at] == 1
    }
    fn bytes<const N: usize>(&self, at: usize) -> [u8; N] {
        std::array::from_fn(|i| self.0[at + i])
    }

    fn version(&self) -> (u8, u8) {
        (self.0[5], self.0[6])
    }
    fn version_text(&self) -> String {
        format!("{}.{}", self.0[5], self.0[6])
    }
    fn require_version(&self, valid: bool) -> Result<()> {
        if valid {
            return Ok(());
        }
        error(ErrorCode::BadVersion, format!(
            "Firmware update required. Expected companion protocol \
             {PROTOCOL_MAJOR}.{PROTOCOL_MINOR}, received {}.", self.version_text()
        ))
    }
    fn require_current(&self) -> Result<()> {
        self.require_version(self.version() == (PROTOCOL_MAJOR, PROTOCOL_MINOR))
    }

    /// The records of a trace report, each at least `size` bytes.
    fn trace<T>(&self, name: &str, size: usize, record: impl Fn(usize) -> T) -> Result<Trace<T>> {
        let (count, stride) = (usize::from(self.u8(7)), usize::from(self.u8(8)));
        if count > 0 && stride < size {
            return error(ErrorCode::BadRecord, format!("{name} record size {stride} is too small."));
        }
        let offsets = (0..count).map(|i| 15 + i * stride);
        Ok(Trace {
            latest_sequence: self.u32(9),
            dropped_count: self.u16(13),
            events: offsets.take_while(|at| at + size <= REPORT_LENGTH).map(record).collect(),
        })
    }
}

fn open(report: &[u8], id: u8) -> Result<Reader<'_>> {
    let Ok(report) = <&Report>::try_from(report) else {
        return error(ErrorCode::BadLength,
            format!("Expected {REPORT_LENGTH} bytes, received {}.", report.len()));
    };
    if report[0] != id {
        return error(ErrorCode::BadReportId,
            format!("Expected report ID {id:#x}, received {:#x}.", report[0]));
    }
    if report[1..5] != MAGIC {
        return error(ErrorCode::BadMagic, "Companion report magic did not match DS5B.");
    }
    Ok(Reader(report))
}

fn open_current(report: &[u8], id: u8) -> Result<Reader<'_>> {
    let reader = open(report, id)?;
    reader.require_current()?;
    Ok(reader)
}

/// Major and minor protocol version of any report.
pub fn report_version(report: &[u8], id: u8) -> Result<(u8, u8)> {
    Ok(open(report, id)?.version())
}

pub fn parse_status(report: &[u8]) -> Result<BridgeStatus> {
    let r = open_current(report, report_id::STATUS)?;
    let status = |bit: u8| r.u8(20) & bit != 0;
    let firmware = |bit: u8| r.u8(28) & bit != 0;
    let personas = [HostPersonaMode::DualSense, HostPersonaMode::Xbox, HostPersonaMode::Ds4];
    let mut supported: Vec<_> = personas
        .into_iter()
        .enumerate()
        .filter(|(i, _)| r.u8(49) & (1 << i) != 0)
        .map(|(_, mode)| mode)
        .collect();
    if supported.is_empty() {
        supported.push(HostPersonaMode::DualSense);
    }
    let connected = r.is_one(7);
    let mute_flags = r.u8(62);
    Ok(BridgeStatus {
        controller_connected: connected,
        controller_type: match r.u8(8) {
            1 => ControllerType::DualSense,
            2 => ControllerType::DualSenseEdge,
            _ => ControllerType::Unknown,
        },
        battery_percent: Some(r.u8(9)).filter(|percent| *percent != 0xff),
        raw_power_state: r.u8(10),
        audio_recent: r.is_one(11),
        haptics_ready: r.is_one(12),
        haptics_gain_percent: r.u16(13),
        speaker_volume_percent: r.u16(29),
        speaker_gain_level: r.u8(57).clamp(1, 7),
        lightbar_color: LightbarColor {
            red: r.u8(31),
            green: r.u8(32),
            blue: r.u8(33),
            brightness_percent: r.u8(34),
        },
        lightbar_override_enabled: r.is_one(59),
        mic_muted: r.is_one(51),
        mute_button_mode: match r.u8(60) {
            1 => MuteButtonMode::Keyboard,
            2 => MuteButtonMode::Quiet,
            3 => MuteButtonMode::Chord,
            _ => MuteButtonMode::Normal,
        },
        mute_keyboard_usage: r.u8(61),
        mute_keyboard_modifiers: mute_flags & MUTE_KEYBOARD_MODIFIER_MASK,
        mute_keyboard_behavior: if mute_flags & MUTE_KEYBOARD_HOLD_FLAG != 0 {
            MuteKeyboardBehavior::Hold
        } else {
            MuteKeyboardBehavior::Tap
        },
        mute_keyboard_chord_starter_enabled: mute_flags & MUTE_KEYBOARD_CHORD_STARTER_FLAG != 0,
        quiet_mode_enabled: r.is_one(63),
        audio_debug: HostAudio {
            usb_host_speaker_volume_percent: r.u8(35),
            usb_host_mic_volume_percent: r.u8(36),
            usb_host_speaker_mute: r.u8(37) != 0,
            usb_host_mic_mute: r.u8(38) != 0,
            last_host_output_length: r.u8(39),
            last_host_output_report_id: r.u8(40),
            last_host_output_count: r.u16(41),
        },
        led_enabled: r.is_one(15),
        idle_disconnect_enabled: r.is_one(16),
        idle_disconnect_timeout_minutes: r.u16(43),
        signal_strength_dbm: (connected && r.is_one(46)).then(|| r.u8(45) as i8),
        usb_suspend_disconnect_enabled: status(0x10),
        sleep_keybind_enabled: status(0x40),
        settings_revision: r.u16(17),
        last_command_result: r.u8(19),
        test_haptics_busy: status(0x01),
        test_haptics_cooldown: status(0x02),
        host_output_recent: status(0x04),
        adaptive_trigger_output_recent: r.is_one(47),
        test_adaptive_triggers_busy: status(0x08),
        uptime_seconds: r.u32(21),
        firmware_version: format!("{}.{}.{}", r.u8(25), r.u8(26), r.u8(27)),
        firmware_flags: FirmwareFlags {
            companion: firmware(0x01),
            dse: firmware(0x02),
            speaker_volume_control: firmware(0x04),
            lightbar_control: firmware(0x08),
            lightbar_override_control: firmware(0x10),
            mute_button_actions: firmware(0x20),
            haptics_buffer_length_control: firmware(0x40),
            adaptive_triggers_control: firmware(0x80),
            usb_suspend_disconnect_control: status(0x20),
            sleep_controller_control: status(0x80),
            polling_rate_control: true,
            host_persona_control: r.u8(49) != 0,
            // Since protocol 1.7, which the version check implies.
            audio_reactive_haptics_control: true,
        },
        host_persona_mode: match r.u8(48) {
            1 => HostPersonaMode::Xbox,
            2 => HostPersonaMode::Ds4,
            _ => HostPersonaMode::DualSense,
        },
        supported_host_persona_modes: supported,
        protocol_version: r.version_text(),
    })
}

/// `allow_older` also takes the ACK of older firmware.
pub fn parse_ack(report: &[u8], allow_older: bool) -> Result<BridgeAck> {
    let r = open(report, report_id::ACK)?;
    let (major, minor) = r.version();
    let older = allow_older && major == PROTOCOL_MAJOR && minor <= PROTOCOL_MINOR;
    if !older {
        r.require_current()?;
    }
    Ok(BridgeAck {
        command_id: r.u8(7),
        command_sequence: r.u8(8),
        result_code: r.u8(9),
        detail_code: r.u8(10),
        settings_revision: r.u16(11),
        uptime_seconds: r.u32(13),
        protocol_version: r.version_text(),
    })
}

pub fn parse_audio_debug(report: &[u8]) -> Result<Trace<AudioDebugEvent>> {
    let r = open_current(report, report_id::AUDIO_DEBUG)?;
    r.trace("Audio debug", 14, |at| AudioDebugEvent {
        sequence: r.u32(at),
        time_us: r.u32(at + 4),
        event_code: r.u8(at + 8),
        args: r.bytes(at + 9),
    })
}

pub fn parse_trigger_trace(report: &[u8]) -> Result<Trace<TriggerTraceEvent>> {
    let r = open_current(report, report_id::TRIGGER_TRACE)?;
    r.trace("Trigger trace", 38, |at| TriggerTraceEvent {
        sequence: r.u16(at),
        time_ms: r.u32(at + 2),
        stage: r.u8(at + 6),
        report_id: r.u8(at + 7),
        length: r.u8(at + 8),
        sequence_tag: r.u8(at + 9),
        flag0: r.u8(at + 10),
        flag1: r.u8(at + 11),
        flag2: r.u8(at + 12),
        motor_power: r.u8(at + 13),
        decision: r.u8(at + 14),
        right_trigger: r.bytes(at + 15),
        left_trigger: r.bytes(at + 26),
    })
}

pub fn parse_feedback_trace(report: &[u8]) -> Result<Trace<FeedbackTraceEvent>> {
    let r = open_current(report, report_id::FEEDBACK_TRACE)?;
    r.trace("Feedback trace", 24, |at| FeedbackTraceEvent {
        sequence: r.u16(at),
        time_ms: r.u32(at + 2),
        stage: r.u8(at + 6),
        report_id: r.u8(at + 7),
        length: r.u8(at + 8),
        sequence_tag: r.u8(at + 9),
        decision: r.u8(at + 10),
        flag0: r.u8(at + 11),
        flag1: r.u8(at + 12),
        flag2: r.u8(at + 13),
        motor_right: r.u8(at + 14),
        motor_left: r.u8(at + 15),
        haptic_peak: r.u8(at + 16),
        haptic_mean: r.u8(at + 17),
        haptic_non_zero: r.u8(at + 18),
        detail0: r.u8(at + 19),
        detail1: r.u8(at + 20),
        detail2: r.u8(at + 21),
        detail3: r.u8(at + 22),
    })
}

pub fn parse_audio_stats(report: &[u8]) -> Result<AudioDebugStats> {
    let r = open_current(report, report_id::AUDIO_STATS)?;
    Ok(AudioDebugStats {
        stats_version: r.u8(7),
        usb_audio_gap_max_us: r.u32(8),
        usb_audio_gap_over1500_count: r.u32(12),
        opus_encode_max_us: r.u32(16),
        opus_encode_over_budget_count: r.u32(20),
        enqueue_to_send_max_us: r.u32(24),
        send_gap_max_us: r.u32(28),
        late_count_over_12000_us: r.u32(32),
        drop_oldest_count: r.u32(36),
        audio_generation_drop_count: r.u32(40),
        non_audio_reports_between_audio_max: r.u32(44),
        bt_audio_queue_depth_max: r.u32(48),
        enqueued_count: r.u32(52),
        sent_count: r.u32(56),
        critical_starving_audio_count: r.u32(60),
    })
}

pub fn parse_audio_status(report: &[u8]) -> Result<AudioStatus> {
    let r = open(report, report_id::AUDIO_STATUS)?;
    let (major, minor) = r.version();
    r.require_version(major == PROTOCOL_MAJOR && (2..=PROTOCOL_MINOR).contains(&minor))?;
    let primary = |bit: u8| r.u8(9) & bit != 0;
    let route = |bit: u8| r.u8(10) & bit != 0;
    Ok(AudioStatus {
        duplex_requested: primary(0x10),
        duplex_active: primary(0x20),
        controller_state_ready: primary(0x40),
        headset_plugged: route(0x01),
        headset_audio_route: route(0x02),
        mic_packets_received: r.u32(25),
        mic_packets_dropped: r.u32(29),
        mic_decode_success: r.u32(33),
        mic_decode_fail: r.u32(37),
        mic_usb_write_success: r.u32(41),
        mic_usb_write_short: r.u32(45),
        mic_usb_conceal_count: r.u32(49),
        mic_plc_count: r.u32(53),
        mic_last_decoded_samples: r.u16(57),
        mic_last_written_bytes: r.u16(59),
        mic_peak_permille: r.u16(61),
        mic_usb_streaming: primary(0x80),
        protocol_version: r.version_text(),
    })
}

/// A command report. `minor` is the bridge's protocol version when it is
/// older than ours; what does not fit in the payload is cut off.
pub fn command_report(command: u8, sequence: u8, value: u16, payload: &[u8], minor: u8) -> Report {
    let mut report = [0; REPORT_LENGTH];
    report[0] = report_id::COMMAND;
    report[1..5].copy_from_slice(&MAGIC);
    report[5..9].copy_from_slice(&[PROTOCOL_MAJOR, minor, command, sequence]);
    report[9..11].copy_from_slice(&value.to_le_bytes());
    let size = payload.len().min(REPORT_LENGTH - 11);
    report[11..11 + size].copy_from_slice(&payload[..size]);
    report
}
