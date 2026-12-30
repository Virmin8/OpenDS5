// SPDX-License-Identifier: MIT
//! Platform-neutral half of one bridged controller: the virtual USB side's
//! frames, the controller's Bluetooth input, the paced audio/haptics packets,
//! the controller mic and the companion app's settings. The platforms keep
//! only their own I/O, behind [`Bluetooth`] and [`Usb`].

use crate::companion::{AudioStatus, Runtime, Settings};
use crate::control::{TRACE_INPUT_AUDIO, TRACE_INPUT_CONTROL, TRACE_OUTPUT};
use crate::input::{InputState, controller_input_active};
use crate::jsonl::Object;
use crate::log::{Level, Logger, Scope};
use crate::{Error, Result, hex};
use std::collections::{HashMap, VecDeque};
use std::f64::consts::TAU;
use std::fmt::Write;
use std::time::{Duration, Instant};
use vds_protocol::audio::{
    AudioChunk, DEFAULT_SPEAKER_BOOST_DB, PcmAudioExtractor, scale_mic_pcm,
};
use vds_protocol::frame::FrameType;
use vds_protocol::opus::{MicAudioDecoder, OpusError};
use vds_protocol::pacing::{AudioQueueTrimmer, HapticsBufferTuner};
use vds_protocol::packet::{
    BT_STATE_REPORT_ID, BT_STATE_REPORT_SIZE, BtInputPayload, HapticsPacketBuilder,
    bt_input_payload_type, bt_input_to_usb_input, bt_mic_opus_payload,
};
use vds_protocol::persona::{
    HostPersona, PersonaState, ds4_feature_report, persona_input_report, persona_output_to_ds5,
};
use vds_protocol::state::{CompanionOverrides, DsOutputState, state_after_audio_packet};
use vds_protocol::trigger::encode_companion_trigger_effect;
use vds_protocol::{
    AUDIO_CHANNELS, AUDIO_SAMPLE_RATE, DsState, HAPTICS_SAMPLE_RATE, PCM_WINDOW_FRAMES,
    SPEAKER_CHANNELS, USB_INPUT_REPORT_SIZE,
};

/// One speaker window (~10.67 ms), the time between audio packets.
pub const AUDIO_INTERVAL: Duration = Duration::from_micros(
    (PCM_WINDOW_FRAMES as u64 * 1_000_000 + AUDIO_SAMPLE_RATE as u64 / 2)
        / AUDIO_SAMPLE_RATE as u64,
);
/// Poll interval while a deferred 0x31 state report waits to be sent.
const PENDING_STATE_POLL: Duration = Duration::from_millis(2);
const MIC_OPEN_RETRY: Duration = Duration::from_millis(250);
const MIC_OPEN_MAX_RESENDS: u32 = 20;
/// A send at most this late keeps the fixed cadence (the next packet follows
/// at once); anything later resyncs, so a stall does not replay a backlog.
const MAX_AUDIO_CATCHUP: Duration = Duration::from_micros(2 * AUDIO_INTERVAL.as_micros() as u64);
const BLOCKED_RETRY: Duration = Duration::from_millis(2);
const MAX_PENDING_CHUNKS: usize = 8;
/// Speaker-silent packets (~1 s) before switching to haptics-only 0x33
/// reports, which take about half the airtime of 0x36.
const HAPTICS_ONLY_AFTER: usize = 94;
/// Mic peak (permille of full scale) above which a packet counts as sound.
const MIC_SOUND_PERMILLE: u16 = 10;
/// Controller audio buffer (3 kHz samples) used while the mic records.
const MIC_BUFFER_LENGTH: u8 = 64;

const HEADSET_OFFSET: usize = 54;
const BATTERY_OFFSET: usize = 53;
const MUTE_BUTTON: (usize, u8) = (10, 0x04);
const MUTE_MODE_CHORD: u8 = 3;
const EVENT_MIC_MUTED: u8 = 0x04;
const EVENT_MIC_UNMUTED: u8 = 0x05;

// WebHID controller test pages: feature report 0x80 runs a command.
const TEST_COMMAND_REPORT: u8 = 0x80;
const TEST_RESULT_REPORT: u8 = 0x81;
const TEST_COMPLETE: u8 = 0x02;
const TEST_AUDIO_DEVICE: u8 = 0x06;
const TEST_WAVEOUT_PREPARE: u8 = 0x04;
const TEST_WAVEOUT_CONTROL: u8 = 0x02;
const TEST_SPEAKER_PARAM: u8 = 0x08;
const WAVEOUT_PERIOD: u32 = AUDIO_SAMPLE_RATE as u32 / 1000;
const WAVEOUT_AMPLITUDE: f64 = 12000.0;

const TRACE_DUMP_BYTES: usize = 96;
const INPUT_GAP_WARN: Duration = Duration::from_millis(20);
const SLOW_WARN: Duration = Duration::from_millis(5);
const FEATURE_SLOW_WARN: Duration = Duration::from_millis(20);

/// The controller's Bluetooth link. Errors mean the link is gone.
pub trait Bluetooth {
    /// Sends an output report without blocking; false when the link is busy.
    fn try_send(&mut self, report: &[u8]) -> Result<bool>;
    /// Asks for a feature report. A link that answers later returns `None` and
    /// its reply goes to [`Port::handle_feature_reply`].
    fn get_feature(&mut self, id: u8) -> Result<Option<Vec<u8>>>;
    fn set_feature(&mut self, report: &[u8]) -> Result<()>;
}

/// The virtual USB controller.
pub trait Usb {
    /// Writes one frame; false when the device's queue is full (dropped).
    fn write_frame(&mut self, kind: FrameType, payload: &[u8]) -> Result<bool>;
}

/// Daemon-wide settings from the companion app and the command line.
#[derive(Clone, Debug, PartialEq)]
pub struct BridgeSettings {
    pub host_persona: HostPersona,
    /// Built-in speaker loudness boost; bypassed with headphones.
    pub speaker_boost_db: f32,
    /// vdsd runs with --mic.
    pub mic_forced: bool,
    /// Off by default: speaker/haptics audio degrades while the mic streams.
    pub mic_allowed: bool,
    pub mic_muted: bool,
    pub mute_led_enabled: bool,
    pub mic_volume_percent: u16,
}

impl Default for BridgeSettings {
    fn default() -> Self {
        Self {
            host_persona: HostPersona::DualSense,
            speaker_boost_db: DEFAULT_SPEAKER_BOOST_DB,
            mic_forced: false,
            mic_allowed: false,
            mic_muted: false,
            mute_led_enabled: true,
            mic_volume_percent: 100,
        }
    }
}

impl BridgeSettings {
    pub fn mic_live(&self) -> bool {
        self.mic_allowed && !self.mic_muted
    }

    /// Takes over the companion settings and returns every port's overrides.
    pub fn apply_companion(&mut self, companion: &Runtime) -> CompanionOverrides {
        let (settings, actuation) = (&companion.settings, &companion.actuation);
        self.host_persona = settings.host_persona;
        self.mic_allowed = self.mic_forced || settings.duplex_enabled;
        self.mic_muted = settings.mic_muted;
        self.mic_volume_percent = settings.mic_volume_percent;
        self.mute_led_enabled = settings.mute_led_enabled;
        self.speaker_boost_db = settings.speaker_boost_db.into();

        // A test effect replaces both persistent ones while it runs.
        let trigger = |persistent, other_target| {
            let effect = match &actuation.test_trigger {
                Some((test, _)) => Some(test).filter(|test| test.target != other_target),
                None => Some(persistent),
            };
            effect.filter(|effect| effect.active).map(encode_companion_trigger_effect)
        };
        CompanionOverrides {
            lightbar_override: settings.lightbar_override_enabled,
            lightbar_color: settings.lightbar_color,
            lightbar_brightness_percent: settings.lightbar_brightness_percent,
            player_led_enabled: settings.player_led_enabled,
            classic_rumble_gain_percent: settings.classic_rumble_gain_percent,
            classic_rumble_v1: settings.classic_rumble_v1,
            trigger_intensity_percent: settings.trigger_effect_intensity_percent,
            left_trigger: trigger(&actuation.persistent_left, 2),
            right_trigger: trigger(&actuation.persistent_right, 1),
            test_rumble_power: actuation.test_rumble.map(|(power, _)| power),
            speaker_volume_percent: settings.speaker_volume_percent,
            speaker_gain_level: settings.speaker_gain_level,
            mic_processing: settings.mic_processing,
            mic_speaker_gain_level: settings.mic_speaker_gain_level,
            ..Default::default()
        }
    }
}

/// What every bridge call needs from the daemon.
pub struct Env<'a> {
    pub settings: &'a mut BridgeSettings,
    pub trace_flags: u32,
    pub logger: &'a dyn Logger,
    pub clock: &'a dyn Fn() -> Instant,
}

impl Env<'_> {
    fn traces(&self, flag: u32) -> bool {
        self.trace_flags & flag != 0
    }

    fn now(&self) -> Instant {
        (self.clock)()
    }

    fn log(&self, scope: Scope, level: Level, text: impl AsRef<str>) {
        self.logger.log(scope, level, text.as_ref());
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Latency {
    count: u64,
    total_us: u64,
    max_us: u64,
}

impl Latency {
    fn add(&mut self, path: &str, label: &str, duration: Duration, slow: Duration, env: &Env) {
        let us = micros(duration);
        self.count += 1;
        self.total_us += us;
        self.max_us = self.max_us.max(us);
        let count = self.count;
        if duration >= slow {
            env.log(Scope::Output, Level::Warn,
                format!("{path} slow {label} latency count={count} latency_us={us}"));
        }
        if at_interval(count, 250) {
            env.log(Scope::Output, Level::Debug, format!(
                "{path} {label} latency summary count={count} avg_us={} max_us={}",
                self.total_us / count, self.max_us
            ));
        }
    }
}

/// Audio delivery stats for the companion Diagnostics view. The controller
/// does not report underruns, so a send gap longer than its audio buffer
/// counts as a probable dropout ("late").
#[derive(Clone, Debug)]
pub struct AudioStats {
    pub buffer_length: u8,
    pub buffer_auto: bool,
    haptics_only: bool,
    last_send: Option<Instant>,
    last_mic_close_resend: Option<Instant>,
    trims_total: u64,
    haptics_only_total: u64,
    packets_total: u64,
    late_total: u64,
    refills_total: u64,
    mic_packets_total: u64,
    mic_while_closed_total: u64,
    /// From opening the mic to its first packet, and to its first sound.
    mic_startup_ms: Option<u64>,
    mic_first_sound_ms: Option<u64>,
    window: StatsWindow,
}

/// Since the previous `audio` control request.
#[derive(Clone, Debug, Default)]
struct StatsWindow {
    start: Option<Instant>,
    packets: u64,
    mic_packets: u64,
    late: u64,
    refills: u64,
    max_gap_us: i64,
}

impl Default for AudioStats {
    fn default() -> Self {
        Self {
            buffer_length: 64,
            buffer_auto: false,
            haptics_only: false,
            last_send: None,
            last_mic_close_resend: None,
            trims_total: 0,
            haptics_only_total: 0,
            packets_total: 0,
            late_total: 0,
            refills_total: 0,
            mic_packets_total: 0,
            mic_while_closed_total: 0,
            mic_startup_ms: None,
            mic_first_sound_ms: None,
            window: Default::default(),
        }
    }
}

/// Counters for traces and the companion's audio status.
#[derive(Default)]
struct Counters {
    last_hid_out: Vec<u8>,
    dropped_usb_frames: u64,
    dropped_audio: u64,
    queue_dropped_audio: u64,
    blocked_audio: u64,
    deferred_state: u64,
    coalesced_state: u64,
    blocked_state: u64,
    audio_usb_frames: u64,
    bt_input: u64,
    bt_input_unknown: u64,
    mic_packets: u64,
    mic_dropped: u64,
    mic_decode_failed: u64,
    mic_forwarded: u64,
    mic_write_short: u64,
    mic_last_bytes: u16,
    mic_peak_permille: u16,
    hid_latency: Latency,
    feature_latency: Latency,
    audio_latency: Latency,
    extract_latency: Latency,
    send_latency: Latency,
    input_write: Latency,
    input_gap_max_us: u64,
    last_input: Option<Instant>,
    last_buttons: Option<[u8; 4]>,
    haptics_seen: bool,
    /// Chunks in the current run of nonzero haptics.
    haptics_burst: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputResult {
    /// Idle Disconnect timed out: the platform should turn the controller off.
    pub idle_timeout: bool,
}

/// One bridged controller.
pub struct Port {
    /// Names the port in logs.
    pub path: String,
    pub output_state: DsOutputState,
    pub persona: HostPersona,
    pub persona_state: PersonaState,
    /// Chunks buffered before sending after the queue ran dry; the trimmer
    /// keeps the standing queue at this depth. Each one is a packet interval
    /// of latency. Windows raises it, since its USB audio is burstier.
    pub audio_prime_chunks: usize,
    /// Raw power status byte of the last input report.
    pub battery_status: Option<u8>,
    pub audio_stats: AudioStats,
    extractor: PcmAudioExtractor,
    waveout_extractor: PcmAudioExtractor,
    mic_decoder: MicAudioDecoder,
    haptics_builder: HapticsPacketBuilder,
    pending_chunks: VecDeque<AudioChunk>,
    last_sent_state: Option<DsState>,
    /// A state report the busy link could not take yet.
    pending_state: Option<(DsState, [u8; BT_STATE_REPORT_SIZE])>,
    next_audio_send: Option<Instant>,
    audio_primed: bool,
    queue_trimmer: AudioQueueTrimmer,
    buffer_tuner: HapticsBufferTuner,
    silent_speaker_packets: usize,
    audio_out_active: bool,
    /// The host is recording, as opposed to the controller mic being open.
    audio_in_requested: bool,
    mic_open: bool,
    mic_opened_at: Option<Instant>,
    mic_open_sent_at: Option<Instant>,
    mic_open_resends: u32,
    mic_first_packet: bool,
    mic_first_sound: bool,
    mic_muted: bool,
    mute_button_down: bool,
    headset: bool,
    headset_mic: bool,
    waveout_to_speaker: bool,
    waveout_active: bool,
    waveout_phase: u32,
    haptics_gain_percent: u16,
    last_activity: Option<Instant>,
    input: InputState,
    feature_cache: HashMap<u8, Vec<u8>>,
    pending_features: Vec<u8>,
    counters: Counters,
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros() as u64
}

/// Whether a repeating event is logged: the first and then every `interval`.
fn at_interval(count: u64, interval: u64) -> bool {
    count == 1 || count.is_multiple_of(interval)
}

fn yes(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn opus(error: OpusError) -> Error {
    Error(error.to_string())
}

impl Port {
    pub fn new(path: impl Into<String>) -> Result<Self> {
        Ok(Self {
            path: path.into(),
            output_state: Default::default(),
            persona: Default::default(),
            persona_state: Default::default(),
            audio_prime_chunks: AudioQueueTrimmer::TARGET_MIN_DEPTH,
            battery_status: None,
            audio_stats: Default::default(),
            extractor: PcmAudioExtractor::new(PCM_WINDOW_FRAMES).map_err(opus)?,
            waveout_extractor: PcmAudioExtractor::new(PCM_WINDOW_FRAMES).map_err(opus)?,
            mic_decoder: MicAudioDecoder::new().map_err(opus)?,
            haptics_builder: Default::default(),
            pending_chunks: Default::default(),
            last_sent_state: None,
            pending_state: None,
            next_audio_send: None,
            audio_primed: false,
            queue_trimmer: Default::default(),
            buffer_tuner: HapticsBufferTuner::new(MIC_BUFFER_LENGTH),
            silent_speaker_packets: 0,
            audio_out_active: false,
            audio_in_requested: false,
            mic_open: false,
            mic_opened_at: None,
            mic_open_sent_at: None,
            mic_open_resends: 0,
            mic_first_packet: false,
            mic_first_sound: false,
            mic_muted: false,
            mute_button_down: false,
            headset: false,
            headset_mic: false,
            waveout_to_speaker: true,
            waveout_active: false,
            waveout_phase: 0,
            haptics_gain_percent: 100,
            last_activity: None,
            input: Default::default(),
            feature_cache: Default::default(),
            pending_features: Vec::new(),
            counters: Default::default(),
        })
    }

    /// Back to a freshly connected controller's state. What was learned about
    /// the link (buffer tuning, prime depth) and the persona stay.
    pub fn reset(&mut self) -> Result<()> {
        let old = std::mem::replace(self, Self::new("")?);
        self.path = old.path;
        self.persona = old.persona;
        self.persona_state = old.persona_state;
        self.audio_prime_chunks = old.audio_prime_chunks;
        self.queue_trimmer = old.queue_trimmer;
        self.buffer_tuner = old.buffer_tuner;
        self.silent_speaker_packets = old.silent_speaker_packets;
        self.haptics_builder.set_buffer_length(old.audio_stats.buffer_length);
        Ok(())
    }

    /// Takes a new persona while the virtual controller is unplugged.
    pub fn set_persona(&mut self, persona: HostPersona) -> Result<()> {
        self.persona = persona;
        self.persona_state = Default::default();
        self.pending_chunks.clear();
        self.audio_primed = false;
        self.extractor = PcmAudioExtractor::new(PCM_WINDOW_FRAMES).map_err(opus)?;
        Ok(())
    }

    /// The controller has the current output state (from the init report).
    pub fn mark_state_sent(&mut self) {
        self.last_sent_state = Some(*self.output_state.state());
    }

    /// Stops audio and the mic after the controller or host went away.
    pub fn on_disconnect(&mut self) {
        self.pending_chunks.clear();
        self.audio_primed = false;
        self.next_audio_send = None;
        self.audio_out_active = false;
        self.audio_in_requested = false;
        self.mic_open = false;
        self.mic_muted = false;
        self.mute_button_down = false;
        self.waveout_active = false;
        self.waveout_phase = 0;
        self.pending_state = None;
    }

    fn speaker_boost_db(&self, settings: &BridgeSettings) -> f32 {
        if self.headset { 0.0 } else { settings.speaker_boost_db }
    }

    /// The companion speaker volume only applies to the built-in speaker.
    fn speaker_volume_percent(&self) -> u16 {
        if self.headset { 100 } else { self.output_state.companion_overrides().speaker_volume_percent }
    }

    fn mic_buffer_length(&self) -> u8 {
        self.audio_stats.buffer_length.max(MIC_BUFFER_LENGTH)
    }

    /// Host audio or the WebHID test tone is playing.
    fn speaker_route_active(&self) -> bool {
        self.audio_out_active || self.waveout_active
    }

    fn write_usb(
        &mut self, usb: &mut dyn Usb, kind: FrameType, payload: &[u8], trace: bool, env: &Env,
    ) -> Result<bool> {
        if usb.write_frame(kind, payload)? {
            return Ok(true);
        }
        self.counters.dropped_usb_frames += 1;
        let count = self.counters.dropped_usb_frames;
        if trace && at_interval(count, 1000) {
            env.log(Scope::Port, Level::Warn,
                format!("{} vDS write queue full count={count}", self.path));
        }
        Ok(false)
    }

    /// Sends a deferred 0x31 state report; false while it is still blocked.
    pub fn flush_pending_state(&mut self, bt: &mut dyn Bluetooth, env: &Env) -> Result<bool> {
        let Some((state, report)) = &self.pending_state else { return Ok(true) };
        let trace = env.traces(TRACE_OUTPUT);
        if bt.try_send(report)? {
            self.last_sent_state = Some(*state);
            self.pending_state = None;
            if trace {
                env.log(Scope::Hid, Level::Debug,
                    format!("{} flushed pending BT 0x31 state report", self.path));
            }
            return Ok(true);
        }
        self.counters.blocked_state += 1;
        let count = self.counters.blocked_state;
        if trace && at_interval(count, 1000) {
            env.log(Scope::Hid, Level::Warn, format!(
                "{} pending BT 0x31 state report still blocked count={count}", self.path
            ));
        }
        Ok(false)
    }

    /// Sends the output state as a 0x31 report if it changed, deferring it
    /// when the link is busy.
    pub fn forward_state(&mut self, bt: &mut dyn Bluetooth, env: &Env, reason: &str) -> Result<()> {
        self.flush_pending_state(bt, env)?;
        let trace = env.traces(TRACE_OUTPUT);
        let debug = |path: &str, text: &str| {
            if trace {
                env.log(Scope::Hid, Level::Debug, format!("{path} {reason} {text}"));
            }
        };
        let state = *self.output_state.state();
        if self.last_sent_state == Some(state) {
            // The controller already has it, so an older deferred one is moot.
            if self.pending_state.take().is_some() {
                self.counters.coalesced_state += 1;
            }
            debug(&self.path, "skipped: BT state unchanged");
            return Ok(());
        }
        if self.pending_state.as_ref().is_some_and(|(pending, _)| *pending == state) {
            debug(&self.path, "skipped: BT state already pending");
            return Ok(());
        }
        let report = self.output_state.build_bt_state_report();
        if bt.try_send(&report)? {
            self.last_sent_state = Some(state);
            self.pending_state = None;
            debug(&self.path, "forwarded as BT 0x31 state report");
            return Ok(());
        }
        if self.pending_state.replace((state, report)).is_some() {
            self.counters.coalesced_state += 1;
        }
        self.counters.deferred_state += 1;
        let count = self.counters.deferred_state;
        if trace && at_interval(count, 1000) {
            env.log(Scope::Hid, Level::Warn, format!(
                "{} deferred BT 0x31 state report count={count} coalesced={}",
                self.path, self.counters.coalesced_state
            ));
        }
        Ok(())
    }

    /// Opens or closes the controller mic to match the settings, and sets the
    /// mute light; callers forward the state afterwards for the light.
    ///
    /// The mic stays open while it is switched on, so a recording starts
    /// without the controller's warm-up; its audio goes to the host only
    /// while that records.
    pub fn sync_mic(&mut self, bt: Option<&mut dyn Bluetooth>, env: &Env) -> Result<()> {
        let open = env.settings.mic_live();
        let open_changed = open != self.mic_open;
        let mute_changed = env.settings.mic_muted != self.mic_muted;
        self.mic_muted = env.settings.mic_muted;
        self.mic_open = open;
        if open_changed {
            self.mic_decoder = MicAudioDecoder::new().map_err(opus)?;
            self.mic_opened_at = Some(env.now());
            self.mic_open_sent_at = self.mic_opened_at;
            self.mic_open_resends = 0;
            self.mic_first_packet = false;
            self.mic_first_sound = false;
        }
        if let Some(bt) = bt
            && (open_changed || (open && mute_changed))
        {
            bt.try_send(&self.output_state.build_bt_mic_state_report(open, self.mic_muted))?;
            if open_changed {
                let buffer = self.mic_buffer_length();
                let sent = bt.try_send(&self.output_state.build_bt_mic_report(open, buffer))?;
                env.log(Scope::InputAudio, Level::Info, format!(
                    "{} controller mic {} sent={}",
                    self.path, if open { "opened" } else { "closed" }, yes(sent)
                ));
            }
        }
        // Lit whenever the mic is not live, like a PS5, unless turned off.
        self.output_state.set_mic_mute_led(env.settings.mute_led_enabled && !open);
        Ok(())
    }

    fn mic_retry_pending(&self) -> bool {
        self.mic_open && !self.mic_first_packet && self.mic_open_resends < MIC_OPEN_MAX_RESENDS
    }

    /// Re-sends the mic open until the first packet arrives; a lost one would
    /// leave the start of a recording silent.
    pub fn retry_mic_open(&mut self, bt: &mut dyn Bluetooth, env: &Env) -> Result<()> {
        let now = env.now();
        let waited = self.mic_open_sent_at.is_none_or(|at| now.duration_since(at) >= MIC_OPEN_RETRY);
        if !self.mic_retry_pending() || !waited {
            return Ok(());
        }
        self.mic_open_sent_at = Some(now);
        self.mic_open_resends += 1;
        bt.try_send(&self.output_state.build_bt_mic_state_report(true, self.mic_muted))?;
        let buffer = self.mic_buffer_length();
        let sent = bt.try_send(&self.output_state.build_bt_mic_report(true, buffer))?;
        env.log(Scope::InputAudio, Level::Debug, format!(
            "{} controller mic open re-sent count={} sent={}",
            self.path, self.mic_open_resends, yes(sent)
        ));
        Ok(())
    }

    /// Caches a feature report from the controller and answers the host if it
    /// asked for it.
    pub fn handle_feature_reply(&mut self, report: &[u8], usb: &mut dyn Usb, env: &Env) -> Result<()> {
        let Some(&id) = report.first() else { return Ok(()) };
        self.store_feature(report);
        let waiting = self.pending_features.iter().position(|pending| *pending == id);
        let trace = env.traces(TRACE_OUTPUT);
        if trace {
            env.log(Scope::Hid, Level::Debug, format!(
                "{} bt feature cached report={} len={} usb_waiting={}",
                self.path, hex::byte(id), report.len(), yes(waiting.is_some())
            ));
        }
        if let Some(index) = waiting {
            self.pending_features.remove(index);
            self.write_usb(usb, FrameType::UsbFeatureReply, report, trace, env)?;
        }
        Ok(())
    }

    /// Caches a feature report without sending it to the host.
    pub fn store_feature(&mut self, report: &[u8]) {
        if let Some(id) = report.first() {
            self.feature_cache.insert(*id, report.to_vec());
        }
    }

    /// Caches a feature report and hands it to the host.
    pub fn cache_feature(&mut self, report: &[u8], usb: &mut dyn Usb, trace: bool, env: &Env) -> Result<()> {
        if !report.is_empty() {
            self.store_feature(report);
            self.write_usb(usb, FrameType::UsbFeatureReply, report, trace, env)?;
        }
        Ok(())
    }

    /// One frame from the virtual USB device; `bt` is `None` while no
    /// controller is connected.
    pub fn handle_usb_frame(
        &mut self,
        kind: FrameType,
        payload: &[u8],
        bt: Option<&mut dyn Bluetooth>,
        usb: &mut dyn Usb,
        env: &Env,
    ) -> Result<()> {
        if kind == FrameType::UsbInterface {
            return self.set_interface(payload, bt, env);
        }
        let trace = env.traces(TRACE_OUTPUT);
        if trace {
            self.trace_usb_frame(kind, payload, env);
        }
        let start = env.now();
        match kind {
            FrameType::UsbHidOut => {
                if self.hid_out(payload, bt, env)? && trace {
                    let elapsed = env.now() - start;
                    self.counters.hid_latency.add(&self.path, "hid_out", elapsed, SLOW_WARN, env);
                }
            }
            FrameType::UsbFeatureGet => {
                if self.feature_get(payload, bt, usb, env)? && trace {
                    let elapsed = env.now() - start;
                    self.counters.feature_latency
                        .add(&self.path, "feature_get", elapsed, FEATURE_SLOW_WARN, env);
                }
            }
            FrameType::UsbFeatureSet => {
                if self.feature_set(payload, bt, usb, env)? && trace {
                    let elapsed = env.now() - start;
                    self.counters.feature_latency
                        .add(&self.path, "feature_set", elapsed, FEATURE_SLOW_WARN, env);
                }
            }
            FrameType::UsbAudioOut if bt.is_some() => self.audio_out(payload, env)?,
            _ => {}
        }
        Ok(())
    }

    fn set_interface(
        &mut self, payload: &[u8], bt: Option<&mut dyn Bluetooth>, env: &Env,
    ) -> Result<()> {
        let &[number, alt, interface, _] = payload else {
            env.log(Scope::Usb, Level::Warn, format!(
                "{} malformed USB interface event len={}", self.path, payload.len()
            ));
            return Ok(());
        };
        let active = alt != 0;
        let (name, streams) = match interface {
            0 => ("hid", false),
            1 => ("audio_out", true),
            2 => ("audio_in", true),
            _ => ("unknown", false),
        };
        let stream = match (streams, active) {
            (true, true) => " stream=on",
            (true, false) => " stream=off",
            _ => "",
        };
        env.log(Scope::Usb, Level::Info, format!(
            "{} USB set_interface type={name} number={number} alt={alt}{stream}", self.path
        ));
        match interface {
            1 => {
                self.audio_out_active = active;
                self.output_state.set_audio_out_stream_active(active, self.headset);
                self.pending_chunks.clear();
                self.audio_primed = false;
                self.next_audio_send = None;
                if active {
                    self.extractor = PcmAudioExtractor::new(PCM_WINDOW_FRAMES).map_err(opus)?;
                }
                if let Some(bt) = bt {
                    let state = if active { "on" } else { "off" };
                    self.forward_state(bt, env, &format!("audio out interface route {state}"))?;
                }
            }
            2 => {
                self.audio_in_requested = active;
                self.sync_mic(bt, env)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn trace_usb_frame(&mut self, kind: FrameType, payload: &[u8], env: &Env) {
        let mut line = format!("{} frame {} len={}", self.path, kind.name(), payload.len());
        let (frames, _) = payload.as_chunks::<{ AUDIO_CHANNELS * 2 }>();
        if kind == FrameType::UsbAudioOut && !frames.is_empty() {
            let mut peaks = [0; AUDIO_CHANNELS];
            for frame in frames {
                for (peak, bytes) in peaks.iter_mut().zip(frame.as_chunks::<2>().0) {
                    *peak = i32::from(i16::from_le_bytes(*bytes)).abs().max(*peak);
                }
            }
            let counters = &mut self.counters;
            counters.audio_usb_frames += 1;
            let first_haptics = !counters.haptics_seen && peaks[2..] != [0, 0];
            counters.haptics_seen |= first_haptics;
            if !at_interval(counters.audio_usb_frames, 250) && !first_haptics {
                return;
            }
            for (channel, peak) in peaks.iter().enumerate() {
                write!(line, " pcm_peak_ch{channel}={peak}").unwrap();
            }
        }
        env.log(Scope::Usb, Level::Debug, line);
    }

    fn trace_hid_out(&mut self, payload: &[u8], env: &Env) {
        let mut line = format!("{} hid out", self.path);
        if let Some(id) = payload.first() {
            write!(line, " report={}", hex::byte(*id)).unwrap();
        }
        // SetStateData follows the report ID; shows whether plain rumble was
        // asked for before HD haptics audio is involved.
        if let [_, flags0, flags1, right, left, ..] = payload {
            write!(line, " flags0={} flags1={} rumble_r={right} rumble_l={left}",
                hex::byte(*flags0), hex::byte(*flags1)).unwrap();
        }
        if let Some(flags) = payload.get(39) {
            write!(line, " light_flags={}", hex::byte(*flags)).unwrap();
        }
        env.log(Scope::Hid, Level::Debug, line);

        if self.counters.last_hid_out == payload {
            return;
        }
        self.counters.last_hid_out = payload.to_vec();
        let mut line =
            format!("{} hid out changed raw={}", self.path, hex::bytes(payload, TRACE_DUMP_BYTES));
        if payload.len() >= 33 && payload[0] == 0x02 {
            write!(line, " right_trigger={} left_trigger={}",
                hex::bytes(&payload[11..22], 11), hex::bytes(&payload[22..33], 11)).unwrap();
        }
        env.log(Scope::Hid, Level::Debug, line);
    }

    /// False when the report was not one to act on.
    fn hid_out(&mut self, payload: &[u8], bt: Option<&mut dyn Bluetooth>, env: &Env) -> Result<bool> {
        let trace = env.traces(TRACE_OUTPUT);
        if trace {
            self.trace_hid_out(payload, env);
        }
        let accepted = if self.persona == HostPersona::DualSense {
            self.output_state.apply_usb_output_report(payload)
        } else {
            match persona_output_to_ds5(self.persona, payload, &mut self.persona_state) {
                Some(report) => self.output_state.apply_usb_output_report(&report),
                None => return Ok(false),
            }
        };
        if !accepted {
            if trace {
                env.log(Scope::Hid, Level::Debug,
                    format!("{} hid out ignored: unsupported output report", self.path));
            }
            return Ok(false);
        }
        if self.speaker_route_active() {
            self.output_state.set_audio_out_stream_active(true, self.headset);
        }
        if trace {
            env.log(Scope::Hid, Level::Debug,
                format!("{} hid out accepted for BT state update", self.path));
        }
        if let Some(bt) = bt {
            self.forward_state(bt, env, "hid out")?;
        }
        Ok(true)
    }

    /// False when the request is not timed.
    fn feature_get(
        &mut self, payload: &[u8], bt: Option<&mut dyn Bluetooth>, usb: &mut dyn Usb, env: &Env,
    ) -> Result<bool> {
        let trace = env.traces(TRACE_OUTPUT);
        let (id, requested) = match *payload {
            [] => return Ok(false),
            [id] => (id, 0),
            [id, length] => (id, u16::from(length)),
            [id, low, high, ..] => (id, u16::from_le_bytes([low, high])),
        };
        match self.persona {
            HostPersona::DualSense => {}
            HostPersona::Ds4 => {
                // Calibration and MAC come from the DualSense's own reports.
                let cached = |id| self.feature_cache.get(&id).map_or(&[][..], Vec::as_slice);
                let reply = ds4_feature_report(id, requested.into(), cached(0x05), cached(0x09));
                self.write_usb(usb, FrameType::UsbFeatureReply, &reply, trace, env)?;
                return Ok(false);
            }
            HostPersona::Xbox360 => return Ok(false),
        }
        let cached = self.feature_cache.get(&id).cloned();
        if trace {
            env.log(Scope::Hid, Level::Debug, format!(
                "{} feature get report={} request_len={requested} cache={} forwarded={}",
                self.path, hex::byte(id), if cached.is_some() { "hit" } else { "miss" },
                yes(bt.is_some() && cached.is_none())
            ));
        }
        if let Some(report) = cached {
            self.write_usb(usb, FrameType::UsbFeatureReply, &report, trace, env)?;
        } else if let Some(bt) = bt {
            self.pending_features.push(id);
            if let Some(reply) = bt.get_feature(id)? {
                self.handle_feature_reply(&reply, usb, env)?;
            }
        }
        Ok(true)
    }

    /// False when the request is not timed.
    fn feature_set(
        &mut self, payload: &[u8], mut bt: Option<&mut dyn Bluetooth>, usb: &mut dyn Usb, env: &Env,
    ) -> Result<bool> {
        // Persona feature writes (DS4 probes) must not reach the DualSense.
        if payload.is_empty() || self.persona != HostPersona::DualSense {
            return Ok(false);
        }
        if env.traces(TRACE_OUTPUT) {
            env.log(Scope::Hid, Level::Debug, format!(
                "{} feature set report={} len={} forwarded={}",
                self.path, hex::byte(payload[0]), payload.len(), yes(bt.is_some())
            ));
            env.log(Scope::Hid, Level::Debug, format!(
                "{} feature set payload={}", self.path, hex::bytes(payload, TRACE_DUMP_BYTES)
            ));
        }
        if payload.len() >= 3 && payload[0] == TEST_COMMAND_REPORT {
            // Some hosts repeat the report ID.
            let command = &payload[if payload[1] == TEST_COMMAND_REPORT { 2 } else { 1 }..];
            if let [device, action, data @ ..] = command {
                self.test_command(*device, *action, data, bt.as_deref_mut(), usb, env)?;
            }
        }
        if let Some(bt) = bt {
            bt.set_feature(payload)?;
        }
        Ok(true)
    }

    /// Answers a WebHID test command, playing the speaker tone itself.
    fn test_command(
        &mut self,
        device: u8,
        action: u8,
        data: &[u8],
        bt: Option<&mut (dyn Bluetooth + '_)>,
        usb: &mut dyn Usb,
        env: &Env,
    ) -> Result<()> {
        let trace = env.traces(TRACE_OUTPUT);
        let mut result = [0; USB_INPUT_REPORT_SIZE];
        result[..4].copy_from_slice(&[TEST_RESULT_REPORT, device, action, TEST_COMPLETE]);
        self.cache_feature(&result, usb, trace, env)?;
        if trace {
            env.log(Scope::Hid, Level::Debug, format!(
                "{} cached WebHID test result device={} action={} status=complete",
                self.path, hex::byte(device), hex::byte(action)
            ));
        }
        let target = |speaker| if speaker { "speaker" } else { "headphone" };
        match (device, action, data) {
            (TEST_AUDIO_DEVICE, TEST_WAVEOUT_PREPARE, _) => {
                self.waveout_to_speaker = data.get(2) == Some(&TEST_SPEAKER_PARAM);
                if trace {
                    env.log(Scope::Output, Level::Debug, format!(
                        "{} WebHID waveout target={}", self.path, target(self.waveout_to_speaker)
                    ));
                }
            }
            (TEST_AUDIO_DEVICE, TEST_WAVEOUT_CONTROL, [enable, ..]) => {
                let enable = *enable != 0;
                let active = enable && self.waveout_to_speaker;
                self.waveout_active = active;
                self.waveout_phase = 0;
                self.waveout_extractor = PcmAudioExtractor::new(PCM_WINDOW_FRAMES).map_err(opus)?;
                self.output_state.set_audio_out_stream_active(active, self.headset);
                self.audio_out_active = active;
                if !active {
                    self.pending_chunks.clear();
                    self.audio_primed = false;
                }
                if let Some(bt) = bt {
                    self.forward_state(bt, env, if active {
                        "WebHID speaker waveout route on"
                    } else {
                        "WebHID waveout route off"
                    })?;
                }
                if trace {
                    env.log(Scope::Output, Level::Info, format!(
                        "{} WebHID waveout {} target={} synthesized={}",
                        self.path, if enable { "on" } else { "off" },
                        target(self.waveout_to_speaker), yes(active)
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Queues host audio; [`Self::flush_audio`] paces it, since USB delivers
    /// it in bursts that would otherwise be audible.
    fn audio_out(&mut self, payload: &[u8], env: &Env) -> Result<()> {
        let trace = env.traces(TRACE_OUTPUT);
        let start = env.now();
        let (boost, volume) = (self.speaker_boost_db(env.settings), self.speaker_volume_percent());
        configure(&mut self.extractor, boost, volume, self.haptics_gain_percent, !self.headset)?;
        let chunks = self.extractor.push_usb_audio(payload).map_err(opus)?;
        let extract_time = env.now() - start;
        let queued = chunks.len();
        let mut dropped = 0;
        for chunk in chunks {
            if trace {
                self.trace_haptics_burst(chunk.has_haptics_signal, env);
            }
            if self.pending_chunks.len() >= MAX_PENDING_CHUNKS {
                self.pending_chunks.pop_front();
                dropped += 1;
            }
            self.pending_chunks.push_back(chunk);
        }
        let counters = &mut self.counters;
        counters.dropped_audio += dropped;
        counters.queue_dropped_audio += dropped;
        let total = counters.dropped_audio;
        if dropped > 0 && (total == dropped || total.is_multiple_of(1000)) {
            env.log(Scope::Output, Level::Warn, format!(
                "{} dropped BT 0x36 haptics packets count={total} queue={} blocked={}",
                self.path, counters.queue_dropped_audio, counters.blocked_audio
            ));
        }
        if trace {
            let elapsed = env.now() - start;
            if queued > 0 {
                env.log(Scope::Output, Level::Debug, format!(
                    "{} audio out queued {queued} BT 0x36 haptics packets pending={} \
                     extract_encode_us={} total_us={}",
                    self.path, self.pending_chunks.len(), micros(extract_time), micros(elapsed)
                ));
            }
            counters.audio_latency.add(&self.path, "audio_out", elapsed, SLOW_WARN, env);
            counters.extract_latency
                .add(&self.path, "audio_extract_encode", extract_time, SLOW_WARN, env);
        }
        Ok(())
    }

    fn trace_haptics_burst(&mut self, signal: bool, env: &Env) {
        let burst = &mut self.counters.haptics_burst;
        if signal {
            if burst.is_none() {
                env.log(Scope::Output, Level::Debug, format!("{} haptics burst start", self.path));
            }
            *burst = Some(burst.unwrap_or(0) + 1);
        } else if let Some(chunks) = burst.take() {
            env.log(Scope::Output, Level::Debug,
                format!("{} haptics burst end chunks={chunks}", self.path));
        }
    }

    /// One Bluetooth interrupt packet from the controller: input or mic audio.
    pub fn handle_bt_input(
        &mut self,
        packet: &[u8],
        read_time: Instant,
        bt: &mut dyn Bluetooth,
        usb: &mut dyn Usb,
        companion: &mut Runtime,
        env: &mut Env,
    ) -> Result<InputResult> {
        let mut result = InputResult::default();
        if bt_input_payload_type(packet) == BtInputPayload::Audio {
            self.mic_packet(packet, read_time, bt, usb, env)?;
            return Ok(result);
        }
        let Some(mut report) = bt_input_to_usb_input(packet) else {
            // Logged without tracing, so an unexpected header shows up if
            // input ever stops. The basic 0x01 report at connect is normal.
            if packet.get(1) == Some(&BT_STATE_REPORT_ID) {
                self.counters.bt_input_unknown += 1;
                let count = self.counters.bt_input_unknown;
                if at_interval(count, 1000) {
                    env.log(Scope::InputControl, Level::Warn, format!(
                        "{} ignored BT input packet count={count} len={} head={}",
                        self.path, packet.len(), hex::bytes(packet, 4)
                    ));
                }
            }
            return Ok(result);
        };

        // Checked on the raw report, before shortcuts or remapping hide
        // buttons.
        let timeout = companion.settings.idle_disconnect_timeout_minutes;
        match self.last_activity {
            Some(last) if !controller_input_active(&report) => {
                if companion.settings.idle_disconnect_enabled
                    && read_time.duration_since(last) > Duration::from_secs(u64::from(timeout) * 60)
                {
                    self.last_activity = Some(read_time);
                    env.log(Scope::Bluetooth, Level::Info, format!(
                        "{} idle for {timeout} min; turning controller off", self.path
                    ));
                    result.idle_timeout = true;
                }
            }
            _ => self.last_activity = Some(read_time),
        }
        self.input.translate(companion, &mut report, env.now());
        self.battery_status = Some(report[BATTERY_OFFSET]).filter(|status| *status != 0xff);

        let trace = env.traces(TRACE_INPUT_CONTROL);
        if trace {
            self.trace_input(&report, read_time, env);
        }
        self.track_mic_and_headset(&report, bt, companion, env)?;

        let persona_report = persona_input_report(self.persona, &report, &mut self.persona_state);
        let host_report = persona_report.as_deref().unwrap_or(&report);
        let start = env.now();
        let wrote = self.write_usb(usb, FrameType::UsbHidIn, host_report, trace, env)?;
        if trace {
            self.trace_input_write(env.now() - start, wrote, report.len(), env);
        }
        Ok(result)
    }

    fn mic_packet(
        &mut self,
        packet: &[u8],
        read_time: Instant,
        bt: &mut dyn Bluetooth,
        usb: &mut dyn Usb,
        env: &Env,
    ) -> Result<()> {
        let trace = env.traces(TRACE_INPUT_AUDIO);
        self.counters.mic_packets += 1;
        if !self.mic_open {
            self.counters.mic_dropped += 1;
            // Tell the controller again, so it stops using airtime on mic
            // packets nobody reads.
            self.audio_stats.mic_while_closed_total += 1;
            let last = self.audio_stats.last_mic_close_resend;
            if last.is_none_or(|last| read_time.duration_since(last) >= Duration::from_secs(1)) {
                self.audio_stats.last_mic_close_resend = Some(read_time);
                let buffer = self.mic_buffer_length();
                let sent = bt.try_send(&self.output_state.build_bt_mic_report(false, buffer))?;
                env.log(Scope::InputAudio, Level::Info, format!(
                    "{} mic packets while closed, re-sent close sent={}", self.path, yes(sent)
                ));
            }
            let count = self.counters.mic_dropped;
            if trace && at_interval(count, 1000) {
                env.log(Scope::InputAudio, Level::Debug, format!(
                    "{} dropped mic packet count={count} reason=audio_in_stream_off", self.path
                ));
            }
            return Ok(());
        }
        let Some(payload) = bt_mic_opus_payload(packet) else {
            self.counters.mic_decode_failed += 1;
            if trace {
                env.log(Scope::InputAudio, Level::Warn,
                    format!("{} malformed mic packet len={}", self.path, packet.len()));
            }
            return Ok(());
        };

        let since_open =
            self.mic_opened_at.map_or(0, |at| read_time.duration_since(at).as_millis() as u64);
        self.audio_stats.mic_packets_total += 1;
        self.audio_stats.window.mic_packets += 1;
        if !self.mic_first_packet {
            self.mic_first_packet = true;
            self.audio_stats.mic_startup_ms = Some(since_open);
            env.log(Scope::InputAudio, Level::Info, format!(
                "{} controller mic first packet after {since_open} ms, open re-sent {} times",
                self.path, self.mic_open_resends
            ));
        }
        let mut pcm = match self.mic_decoder.decode(payload) {
            Ok(pcm) => pcm,
            Err(error) => {
                self.counters.mic_decode_failed += 1;
                if trace {
                    env.log(Scope::InputAudio, Level::Warn, format!(
                        "{} mic decode failed count={}: {error}",
                        self.path, self.counters.mic_decode_failed
                    ));
                }
                return Ok(());
            }
        };
        let peak = scale_mic_pcm(&mut pcm, env.settings.mic_volume_percent, self.mic_muted);
        self.counters.mic_peak_permille = peak;
        if !self.mic_first_sound && peak >= MIC_SOUND_PERMILLE {
            self.mic_first_sound = true;
            self.audio_stats.mic_first_sound_ms = Some(since_open);
            env.log(Scope::InputAudio, Level::Info, format!(
                "{} controller mic first sound after {since_open} ms", self.path
            ));
        }
        self.counters.mic_last_bytes = pcm.len() as u16;
        if !self.audio_in_requested {
            return Ok(());
        }
        let wrote = self.write_usb(usb, FrameType::UsbAudioIn, &pcm, trace, env)?;
        self.counters.mic_forwarded += 1;
        self.counters.mic_write_short += u64::from(!wrote);
        let count = self.counters.mic_forwarded;
        if trace && at_interval(count, 1000) {
            env.log(Scope::InputAudio, Level::Debug, format!(
                "{} mic forwarded count={count} len={} written={}", self.path, pcm.len(), yes(wrote)
            ));
        }
        Ok(())
    }

    fn trace_input(&mut self, report: &[u8], read_time: Instant, env: &Env) {
        let counters = &mut self.counters;
        counters.bt_input += 1;
        if let Some(last) = counters.last_input.replace(read_time) {
            let gap = read_time.duration_since(last);
            counters.input_gap_max_us = counters.input_gap_max_us.max(micros(gap));
            if gap >= INPUT_GAP_WARN {
                env.log(Scope::InputControl, Level::Warn, format!(
                    "{} input gap count={} gap_us={}", self.path, counters.bt_input, micros(gap)
                ));
            }
        }
        let buttons: [u8; 4] = *report[8..].first_chunk().unwrap();
        if counters.last_buttons.replace(buttons) != Some(buttons) {
            env.log(Scope::InputControl, Level::Debug,
                format!("{} buttons changed raw={}", self.path, hex::bytes(&buttons, 4)));
        }
    }

    fn trace_input_write(&mut self, elapsed: Duration, wrote: bool, length: usize, env: &Env) {
        let count = self.counters.bt_input;
        let us = micros(elapsed);
        let write = &mut self.counters.input_write;
        write.count += 1;
        write.total_us += us;
        write.max_us = write.max_us.max(us);
        if elapsed >= SLOW_WARN {
            env.log(Scope::InputControl, Level::Warn, format!(
                "{} slow input write count={count} write_us={us} written={}", self.path, yes(wrote)
            ));
        }
        if at_interval(count, 1000) {
            env.log(Scope::InputControl, Level::Debug, format!(
                "{} input summary count={count} len={length} avg_write_us={} max_write_us={} \
                 max_gap_us={}",
                self.path, write.total_us / write.count, write.max_us,
                self.counters.input_gap_max_us
            ));
        }
    }

    /// Follows the Mute button and the headset jack.
    fn track_mic_and_headset(
        &mut self, report: &[u8], bt: &mut dyn Bluetooth, companion: &mut Runtime, env: &mut Env,
    ) -> Result<()> {
        let headset = report[HEADSET_OFFSET] & 0x01 != 0;
        let headset_mic = report[HEADSET_OFFSET] & 0x02 != 0;
        let mute_down = report[MUTE_BUTTON.0] & MUTE_BUTTON.1 != 0;
        let mute_pressed = mute_down && !self.mute_button_down;
        self.mute_button_down = mute_down;
        let headset_mic_changed = headset_mic != self.headset_mic;
        self.headset_mic = headset_mic;

        // Mute switches the mic on and off like the app's Microphone switch,
        // unless it starts chords. There are no keyboard or quiet modes here,
        // so those act as Normal.
        if mute_pressed && companion.settings.mute_button_mode != MUTE_MODE_CHORD {
            let on = !env.settings.mic_live();
            companion.set_mic(on);
            env.settings.mic_allowed = env.settings.mic_forced || on;
            env.settings.mic_muted = !on;
            companion.queue_event(if on { EVENT_MIC_UNMUTED } else { EVENT_MIC_MUTED });
            self.sync_mic(Some(bt), env)?;
            self.forward_state(bt, env, "mic mute")?;
            env.log(Scope::InputAudio, Level::Info, format!(
                "{} mic {} (Mute button)", self.path, if on { "on" } else { "off" }
            ));
        } else if headset_mic_changed && self.mic_open {
            bt.try_send(&self.output_state.build_bt_mic_state_report(true, self.mic_muted))?;
        }

        if headset != self.headset {
            self.headset = headset;
            let rerouted = self.speaker_route_active();
            if rerouted {
                self.output_state.set_audio_out_stream_active(true, headset);
            }
            env.log(Scope::Output, Level::Info, format!("{} headphones {}", self.path, if headset {
                "plugged in; stereo, speaker boost off"
            } else {
                "unplugged; mono speaker, boost on"
            }));
            if rerouted {
                self.forward_state(bt, env, "headset route change")?;
            }
        }
        if headset_mic_changed && env.traces(TRACE_INPUT_CONTROL) {
            env.log(Scope::InputControl, Level::Info, format!(
                "{} headset mic {}", self.path, if headset_mic { "plugged" } else { "unplugged" }
            ));
        }
        Ok(())
    }

    /// After the queue runs dry, sending waits for `audio_prime_chunks`. That
    /// stays as latency for the rest of the stream, but one chunk is too few:
    /// USB bursts do not line up with the send times and the queue keeps
    /// running dry. The test tone queues one chunk at a time, so it is exempt.
    fn audio_chunk_ready(&self) -> bool {
        let needed =
            if self.audio_primed || self.waveout_active { 1 } else { self.audio_prime_chunks };
        self.pending_chunks.len() >= needed
    }

    /// When this port next needs service, or `None` with nothing scheduled.
    pub fn next_wakeup(&self, now: Instant) -> Option<Instant> {
        let mic = self.mic_open_sent_at.filter(|_| self.mic_retry_pending()).map(|at| at + MIC_OPEN_RETRY);
        let state = self.pending_state.as_ref().map(|_| now + PENDING_STATE_POLL);
        let audio = (self.audio_chunk_ready() || self.waveout_active)
            .then(|| self.next_audio_send.unwrap_or(now));
        [mic, state, audio].into_iter().flatten().min()
    }

    /// Sends at most one paced audio packet; false when the link was busy
    /// (retry soon).
    pub fn flush_audio(&mut self, bt: &mut dyn Bluetooth, env: &Env) -> Result<bool> {
        if self.pending_chunks.is_empty() {
            if self.audio_primed {
                // Ran dry mid-stream: the next packets wait for a refill.
                self.audio_stats.refills_total += 1;
                self.audio_stats.window.refills += 1;
            }
            self.audio_primed = false;
            return Ok(true);
        }
        let now = env.now();
        if !self.audio_chunk_ready() || self.next_audio_send.is_some_and(|at| now < at) {
            return Ok(true);
        }
        if !self.audio_primed {
            self.queue_trimmer.reset();
        }
        if self.queue_trimmer.should_trim(self.pending_chunks.len(), self.audio_prime_chunks) {
            // A standing backlog is pure latency: skip one chunk to drain it.
            self.pending_chunks.pop_front();
            self.audio_stats.trims_total += 1;
        }

        let trace = env.traces(TRACE_OUTPUT);
        let mic = self.mic_open;
        let buffer = if mic { self.mic_buffer_length() } else { self.audio_stats.buffer_length };
        self.haptics_builder.set_buffer_length(buffer);
        // The smallest packet that carries what is live.
        let Some(chunk) = self.pending_chunks.front() else { return Ok(true) };
        let speaker_signal = chunk.has_speaker_signal;
        let haptics_only = !self.waveout_active
            && self.silent_speaker_packets >= HAPTICS_ONLY_AFTER
            && !speaker_signal;
        let state = *self.output_state.state();
        let builder = &mut self.haptics_builder;
        let start = env.now();
        let sent = if haptics_only {
            bt.try_send(&builder.build_haptics_only_packet(&chunk.haptics, &state, mic, self.headset))?
        } else {
            bt.try_send(&builder.build_packet(&chunk.haptics, &chunk.speaker, &state, mic, self.headset))?
        };
        if !sent {
            self.counters.dropped_audio += 1;
            self.counters.blocked_audio += 1;
            self.next_audio_send = Some(env.now() + BLOCKED_RETRY);
            let count = self.counters.blocked_audio;
            if trace && at_interval(count, 1000) {
                env.log(Scope::Output, Level::Warn, format!(
                    "{} pending BT 0x36 haptics packet still blocked count={count}", self.path
                ));
            }
            return Ok(false);
        }
        let sent_at = env.now();
        self.pending_chunks.pop_front();
        self.audio_primed = true;
        self.silent_speaker_packets =
            if speaker_signal { 0 } else { (self.silent_speaker_packets + 1).min(HAPTICS_ONLY_AFTER) };
        // Audio packets omit the mic fields, so a pending mic change still
        // needs its own state report.
        let known = state_after_audio_packet(self.last_sent_state.as_ref(), &state);
        self.last_sent_state = Some(known);
        self.pending_state.take_if(|(pending, _)| *pending == known);

        self.record_send(sent_at, haptics_only);
        // Stepping from the previous deadline keeps the cadence without
        // accumulating wakeup rounding.
        let mut deadline = self.next_audio_send.unwrap_or(start) + AUDIO_INTERVAL;
        if sent_at.saturating_duration_since(deadline) > MAX_AUDIO_CATCHUP {
            deadline = sent_at + AUDIO_INTERVAL;
        }
        self.next_audio_send = Some(deadline);
        if trace {
            self.counters.send_latency
                .add(&self.path, "audio_bt_send", sent_at - start, SLOW_WARN, env);
        }
        Ok(true)
    }

    fn record_send(&mut self, sent_at: Instant, haptics_only: bool) {
        let stats = &mut self.audio_stats;
        stats.haptics_only = haptics_only;
        stats.haptics_only_total += u64::from(haptics_only);
        stats.packets_total += 1;
        stats.window.packets += 1;
        let Some(last) = stats.last_send.replace(sent_at) else { return };
        let gap = sent_at.duration_since(last);
        // Longer pauses are the stream stopping, not a late packet.
        if gap >= Duration::from_secs(1) {
            return;
        }
        let gap_us = gap.as_micros() as i64;
        stats.window.max_gap_us = stats.window.max_gap_us.max(gap_us);
        if gap_us > i64::from(stats.buffer_length) * 1_000_000 / HAPTICS_SAMPLE_RATE as i64 {
            stats.late_total += 1;
            stats.window.late += 1;
        }
        if stats.buffer_auto {
            stats.buffer_length = self.buffer_tuner.on_send(gap_us);
            self.haptics_builder.set_buffer_length(stats.buffer_length);
        }
    }

    /// Queues the WebHID speaker test tone (1 kHz) while it is on.
    pub fn enqueue_waveout(&mut self, env: &Env) -> Result<()> {
        if !self.waveout_active || !self.pending_chunks.is_empty() {
            return Ok(());
        }
        let mut pcm = [0u8; PCM_WINDOW_FRAMES * AUDIO_CHANNELS * 2];
        for frame in pcm.as_chunks_mut::<{ AUDIO_CHANNELS * 2 }>().0 {
            let angle = TAU * f64::from(self.waveout_phase) / f64::from(WAVEOUT_PERIOD);
            let sample = ((angle.sin() * WAVEOUT_AMPLITUDE) as i16).to_le_bytes();
            self.waveout_phase = (self.waveout_phase + 1) % WAVEOUT_PERIOD;
            for channel in &mut frame.as_chunks_mut::<2>().0[..SPEAKER_CHANNELS] {
                *channel = sample;
            }
        }
        let (boost, volume) = (self.speaker_boost_db(env.settings), self.speaker_volume_percent());
        configure(&mut self.waveout_extractor, boost, volume, self.haptics_gain_percent, !self.headset)?;
        self.pending_chunks.extend(self.waveout_extractor.push_usb_audio(&pcm).map_err(opus)?);
        if env.traces(TRACE_OUTPUT) && !self.pending_chunks.is_empty() {
            env.log(Scope::Output, Level::Debug, format!(
                "{} queued WebHID speaker waveout chunk pending={}",
                self.path, self.pending_chunks.len()
            ));
        }
        Ok(())
    }

    /// Applies companion settings and forwards the resulting state.
    pub fn apply_companion(
        &mut self,
        settings: &Settings,
        overrides: CompanionOverrides,
        bt: &mut dyn Bluetooth,
        env: &Env,
    ) -> Result<()> {
        self.haptics_gain_percent = settings.haptics_gain_percent;
        self.audio_stats.buffer_auto = settings.haptics_buffer_auto;
        self.audio_stats.buffer_length = if settings.haptics_buffer_auto {
            self.buffer_tuner.buffer_length()
        } else {
            settings.haptics_buffer_length
        };
        self.haptics_builder.set_buffer_length(self.audio_stats.buffer_length);
        self.output_state.set_companion_overrides(overrides);
        self.sync_mic(Some(bt), env)?;
        if let Err(error) = self.forward_state(bt, env, "companion update") {
            env.log(Scope::Companion, Level::Warn,
                format!("{} companion state send failed: {error}", self.path));
        }
        Ok(())
    }

    /// This port's entry in the `audio` control reply; starts a new window.
    pub fn audio_stats_json(&mut self, now: Instant, settings: &BridgeSettings) -> String {
        let mut limiter = self.extractor.enhancer.take_limiter_stats();
        limiter.merge(&self.waveout_extractor.enhancer.take_limiter_stats());
        let stats = &mut self.audio_stats;
        let next = StatsWindow { start: Some(now), ..Default::default() };
        let window = std::mem::replace(&mut stats.window, next);
        let stats = &self.audio_stats;
        let seconds = window.start.map_or(0.0, |start| now.duration_since(start).as_secs_f64());
        let per_second = |count: u64| if seconds > 0.0 { count as f64 / seconds } else { 0.0 };
        let streaming = stats.last_send
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(250));
        let mode = match (streaming, stats.haptics_only, self.mic_open) {
            (true, true, false) => "haptics",
            (true, true, true) => "haptics+mic",
            (true, false, false) => "haptics+speaker",
            (true, false, true) => "haptics+speaker+mic",
            (false, _, true) => "mic",
            (false, _, false) => "idle",
        };
        let ms = |value: Option<u64>| value.map_or(-1, |ms| ms as i64);
        let one = |value: f64| format!("{value:.1}");
        Object::default()
            .string("path", &self.path)
            .bool("streaming", streaming)
            .raw("buffer_length", stats.buffer_length)
            .raw("buffer_ms", one(1000.0 * f64::from(stats.buffer_length) / HAPTICS_SAMPLE_RATE as f64))
            .bool("buffer_auto", stats.buffer_auto)
            .raw("trims_total", stats.trims_total)
            .bool("haptics_only", stats.haptics_only)
            .string("packet_mode", mode)
            .bool("mic_open", self.mic_open)
            .raw("mic_packets_per_second", one(per_second(window.mic_packets)))
            .raw("mic_packets_total", stats.mic_packets_total)
            .raw("mic_startup_ms", ms(stats.mic_startup_ms))
            .raw("mic_first_sound_ms", ms(stats.mic_first_sound_ms))
            .raw("mic_while_closed_total", stats.mic_while_closed_total)
            .raw("haptics_only_total", stats.haptics_only_total)
            .raw("window_seconds", format!("{seconds:.2}"))
            .raw("packets_per_second", one(per_second(window.packets)))
            .raw("max_gap_ms", one(window.max_gap_us as f64 / 1000.0))
            .raw("late", window.late)
            .raw("refills", window.refills)
            .raw("packets_total", stats.packets_total)
            .raw("late_total", stats.late_total)
            .raw("refills_total", stats.refills_total)
            .raw("queue_depth", self.pending_chunks.len())
            .raw("queue_dropped_total", self.counters.queue_dropped_audio)
            .raw("blocked_total", self.counters.blocked_audio)
            .bool("headphones", self.headset)
            .bool("speaker_mono", !self.headset)
            .raw("speaker_boost_db", one(self.speaker_boost_db(settings).into()))
            .raw("speaker_limiting_db", one(limiter.average_db().into()))
            .raw("speaker_limiting_max_db", one(limiter.max_reduction_db.into()))
            .raw("speaker_volume_percent", self.speaker_volume_percent())
            .raw("haptics_gain_percent", self.haptics_gain_percent)
            .finish()
    }

    /// Mic and headset state for the companion AUDIO_STATUS report.
    pub fn audio_status(&self) -> AudioStatus {
        let counters = &self.counters;
        AudioStatus {
            controller_ready: true,
            duplex_active: self.mic_open,
            mic_streaming: self.audio_in_requested,
            headset_plugged: self.headset,
            headset_route: self.headset && self.speaker_route_active(),
            mic_packets_received: counters.mic_packets as u32,
            mic_packets_dropped: counters.mic_dropped as u32,
            mic_decode_success: counters.mic_forwarded as u32,
            mic_decode_fail: counters.mic_decode_failed as u32,
            mic_write_success: (counters.mic_forwarded - counters.mic_write_short) as u32,
            mic_write_short: counters.mic_write_short as u32,
            mic_last_decoded_samples: counters.mic_last_bytes / 4,
            mic_last_written_bytes: counters.mic_last_bytes,
            mic_peak_permille: counters.mic_peak_permille,
        }
    }
}

fn configure(
    extractor: &mut PcmAudioExtractor, boost_db: f32, volume: u16, haptics_gain: u16, mono: bool,
) -> Result<()> {
    extractor.enhancer.set_boost_db(boost_db);
    extractor.enhancer.set_volume_percent(volume);
    extractor.haptics.set_gain_percent(haptics_gain);
    extractor.set_speaker_mono(mono).map_err(opus)
}
