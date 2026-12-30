// SPDX-License-Identifier: MIT
//! The virtual controller's USB behaviour: control requests, HID input
//! queueing, the feature report cache and isochronous pacing. No I/O, threads
//! or clocks; [`crate::device`] adds those.

use crate::profile::{DS5, Profile};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use vds_protocol::frame::{FrameType, MAX_PAYLOAD};

// Linux errno values, as USB/IP carries them.
pub const EPIPE: i32 = -32;
pub const EOVERFLOW: i32 = -75;
pub const ECONNRESET: i32 = -104;

const RET_SUBMIT: u32 = 3;
const RET_UNLINK: u32 = 4;

const HID_PACKET: usize = 64;
/// 48 kHz 16-bit: stereo from the mic, four channels to the controller.
const AUDIO_IN_BYTES_PER_MS: u32 = 192;
const AUDIO_OUT_BYTES_PER_MS: u32 = 384;
const AUDIO_IN_QUEUE: usize = AUDIO_IN_BYTES_PER_MS as usize * 100;
/// -100 dB to 0 dB in 1/256 dB.
const VOLUME_MIN: i16 = -100 * 256;
/// What Windows was always told, so its volume slider keeps its scale.
const WINDOWS_VOLUME_MIN: i16 = -9727;
/// How far behind a Windows stream may be and still catch up.
const WINDOWS_CATCH_UP: Duration = Duration::from_millis(250);
/// Mic audio collected before a Windows recording starts.
const WINDOWS_MIC_PRIME: usize = AUDIO_IN_BYTES_PER_MS as usize * 40;

/// Whose USB stack is on the other end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Host {
    #[default]
    Linux,
    /// Sends audio in bursts, so audio is taken as it comes and only the
    /// replies are paced; leaves the speaker volume to the device.
    Windows,
}

/// Receives frames for vdsd. Returns false when one was dropped because vdsd
/// is behind, which must never stall the USB pipes.
pub trait FrameSink: Send + Sync {
    fn frame(&self, kind: FrameType, payload: &[u8]) -> bool;
}

/// A decoded CMD_SUBMIT.
#[derive(Clone, Debug, Default)]
pub struct Submit {
    pub seqnum: u32,
    pub dir_in: bool,
    pub endpoint: u32,
    pub length: u32,
    /// As sent: 0, or -1 from some Windows clients, unless isochronous.
    pub packets: i32,
    pub setup: [u8; 8],
    pub data: Vec<u8>,
    pub iso: Vec<IsoPacket>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IsoPacket {
    pub offset: u32,
    pub length: u32,
    pub actual: u32,
    pub status: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Plain,
    IsoOut,
    IsoIn,
    UnlinkReply,
}

/// A request on its way to a reply.
#[derive(Debug)]
pub struct Urb {
    kind: Kind,
    seqnum: u32,
    dir_in: bool,
    length: u32,
    packets: i32,
    status: i32,
    /// Bytes an OUT transfer consumed.
    out_actual: u32,
    /// Its audio went to vdsd already.
    delivered: bool,
    data: Vec<u8>,
    iso: Vec<IsoPacket>,
    error_count: i32,
    start_frame: i32,
    /// Paced: not before this time.
    ready: Option<Instant>,
    feature_id: u8,
    /// Control IN: the smaller of wLength and the buffer length.
    reply_limit: usize,
}

impl Urb {
    fn reply(mut self, status: i32) -> Self {
        self.status = status;
        self
    }

    fn with_data(mut self, data: &[u8], limit: usize) -> Self {
        self.data = data[..data.len().min(limit)].to_vec();
        self.status = 0;
        self
    }

    /// Hands isochronous audio to vdsd and returns the reply's bytes.
    pub fn complete(mut self, sink: &dyn FrameSink) -> Vec<u8> {
        if self.kind == Kind::IsoOut && self.status == 0 && !self.delivered {
            self.deliver_audio(sink);
        }
        self.to_wire()
    }

    /// One frame per run of adjacent packets.
    fn deliver_audio(&mut self, sink: &dyn FrameSink) {
        self.delivered = true;
        let mut run = 0..0;
        let flush = |run: &std::ops::Range<usize>| {
            if !run.is_empty() {
                sink.frame(FrameType::UsbAudioOut, &self.data[run.clone()]);
            }
        };
        for packet in &mut self.iso {
            let start = packet.offset as usize;
            let end = start + packet.length as usize;
            if end > self.data.len() {
                packet.status = EOVERFLOW;
                self.error_count += 1;
                continue;
            }
            packet.actual = packet.length;
            self.out_actual += packet.length;
            if start == end {
                continue;
            }
            if !run.is_empty() && start == run.end && end - run.start <= MAX_PAYLOAD {
                run.end = end;
            } else {
                flush(&run);
                run = start..end;
            }
        }
        flush(&run);
    }

    fn to_wire(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(48 + self.data.len() + self.iso.len() * 16);
        let mut put = |value: u32| bytes.extend(value.to_be_bytes());
        if self.kind == Kind::UnlinkReply {
            for value in [RET_UNLINK, self.seqnum, 0, 0, 0, self.status as u32] {
                put(value);
            }
            bytes.resize(48, 0);
            return bytes;
        }
        let actual = if self.status != 0 {
            0
        } else if self.packets > 0 {
            self.iso.iter().map(|packet| packet.actual).sum()
        } else if self.dir_in {
            self.data.len() as u32
        } else {
            self.out_actual
        };
        for value in [
            RET_SUBMIT, self.seqnum, 0, 0, 0, self.status as u32, actual,
            self.start_frame as u32, self.packets as u32, self.error_count as u32, 0, 0,
        ] {
            put(value);
        }
        if self.dir_in {
            bytes.extend(&self.data[..actual as usize]);
        }
        for packet in &self.iso {
            let (actual, status) =
                if self.status == 0 { (packet.actual, packet.status) } else { (0, self.status) };
            for value in [packet.offset, packet.length, actual, status as u32] {
                bytes.extend(value.to_be_bytes());
            }
        }
        bytes
    }
}

/// What to do next, from [`Model::next`].
#[derive(Debug)]
pub enum Next {
    Complete(Urb),
    WaitUntil(Instant),
    Idle,
}

pub struct Model {
    host: Host,
    profile: &'static Profile,
    /// Frame numbers count milliseconds from here.
    epoch: Instant,
    configuration: u8,
    audio_out_alt: u8,
    audio_in_alt: u8,
    hid_idle: u8,
    hid_protocol: u8,
    /// Speaker, mic.
    mute: [u8; 2],
    volume: [i16; 2],
    features: HashMap<u8, Vec<u8>>,
    /// Untimed replies, then timed ones by due time.
    completions: VecDeque<Urb>,
    pending_input: VecDeque<Urb>,
    pending_features: Vec<Urb>,
    /// The newest input report no request has taken yet.
    input: Option<Vec<u8>>,
    audio_in: VecDeque<u8>,
    audio_in_primed: bool,
    iso_out_ready: Option<Instant>,
    iso_in_ready: Option<Instant>,
    hid_in_ready: Option<Instant>,
}

type Control = Result<Vec<u8>, i32>;

impl Model {
    pub fn new(epoch: Instant, host: Host) -> Self {
        Self {
            host,
            profile: &DS5,
            epoch,
            configuration: 0,
            audio_out_alt: 0,
            audio_in_alt: 0,
            hid_idle: 0,
            hid_protocol: 0,
            mute: [0; 2],
            volume: [if host == Host::Windows { 0 } else { VOLUME_MIN }; 2],
            features: HashMap::new(),
            completions: VecDeque::new(),
            pending_input: VecDeque::new(),
            pending_features: Vec::new(),
            input: None,
            audio_in: VecDeque::new(),
            audio_in_primed: false,
            iso_out_ready: None,
            iso_in_ready: None,
            hid_in_ready: None,
        }
    }

    pub fn profile(&self) -> &'static Profile {
        self.profile
    }

    pub fn set_profile(&mut self, profile: &'static Profile) {
        self.profile = profile;
        self.reset();
    }

    /// Forgets USB state, queued input and audio, and the feature cache;
    /// requests in flight stay.
    pub fn reset(&mut self) {
        *self = Self {
            profile: self.profile,
            completions: std::mem::take(&mut self.completions),
            pending_input: std::mem::take(&mut self.pending_input),
            pending_features: std::mem::take(&mut self.pending_features),
            ..Self::new(self.epoch, self.host)
        };
    }

    /// Drops requests in flight and pacing at a session's start and end.
    pub fn clear_requests(&mut self) {
        self.completions.clear();
        self.pending_input.clear();
        self.pending_features.clear();
        self.iso_out_ready = None;
        self.iso_in_ready = None;
        self.hid_in_ready = None;
    }

    pub fn next(&mut self, now: Instant) -> Next {
        match self.completions.front().map(|urb| urb.ready) {
            None => Next::Idle,
            Some(Some(due)) if now < due => Next::WaitUntil(due),
            Some(_) => {
                let mut urb = self.completions.pop_front().unwrap();
                if urb.kind == Kind::IsoIn && urb.status == 0 {
                    self.fill_audio_in(&mut urb);
                }
                Next::Complete(urb)
            }
        }
    }

    /// Untimed replies must not wait behind audio: a SET_INTERFACE would time
    /// out while a stream keeps the queue full.
    fn finish(&mut self, urb: Urb) {
        let after = |queued: &Urb| match (queued.ready, urb.ready) {
            (Some(queued), Some(ready)) => queued > ready,
            (Some(_), None) => true,
            (None, _) => false,
        };
        let index = self.completions.iter().position(after).unwrap_or(self.completions.len());
        self.completions.insert(index, urb);
    }

    fn finish_input(&mut self, mut urb: Urb, now: Instant) {
        let start = self.hid_in_ready.map_or(now, |ready| ready.max(now));
        urb.ready = Some(start + Duration::from_micros(self.profile.hid_in_interval_us));
        self.hid_in_ready = urb.ready;
        self.finish(urb);
    }

    fn finish_audio(&mut self, mut urb: Urb, now: Instant) {
        let input = urb.kind == Kind::IsoIn;
        let total: u64 = urb.iso.iter()
            .map(|packet| u64::from(if input { packet.length.min(AUDIO_IN_BYTES_PER_MS) } else { packet.length }))
            .sum();
        // One descriptor can hold several milliseconds, so pace by the audio's
        // duration rather than the packet count.
        let us = if total > 0 {
            let rate = if input { AUDIO_IN_BYTES_PER_MS } else { AUDIO_OUT_BYTES_PER_MS };
            (total * 1000).div_ceil(rate.into()).max(1000)
        } else {
            urb.packets.max(1) as u64 * 1000
        };
        let next = if input { &mut self.iso_in_ready } else { &mut self.iso_out_ready };
        let duration = Duration::from_micros(us);
        let start = match (self.host, *next) {
            (_, None) => now,
            (Host::Linux, Some(ready)) => ready.max(now),
            (Host::Windows, Some(ready)) if ready + WINDOWS_CATCH_UP < now => now,
            (Host::Windows, Some(ready)) => ready,
        };
        urb.start_frame = start.saturating_duration_since(self.epoch).as_millis() as i32;
        *next = Some(start + duration);
        urb.ready = if self.host == Host::Windows { Some(start) } else { *next };
        self.finish(urb);
    }

    pub fn submit(&mut self, request: Submit, now: Instant, sink: &dyn FrameSink) {
        let Submit { seqnum, dir_in, endpoint, length, packets, setup, data, iso } = request;
        let mut urb = Urb {
            kind: Kind::Plain,
            seqnum,
            dir_in,
            length,
            packets,
            status: 0,
            out_actual: 0,
            delivered: false,
            data: Vec::new(),
            iso,
            error_count: 0,
            start_frame: 0,
            ready: None,
            feature_id: 0,
            reply_limit: 0,
        };
        if endpoint == 0 {
            return self.control(urb, setup, &data, sink);
        }
        let address = endpoint as u8 | if dir_in { 0x80 } else { 0 };
        let audio = self.profile.audio.filter(|_| packets > 0);
        if packets <= 0 && address == self.profile.hid_in_endpoint {
            match self.input.take() {
                Some(report) => self.finish_input(urb.with_data(&report, length as usize), now),
                None => self.pending_input.push_back(urb),
            }
        } else if packets <= 0 && address == self.profile.hid_out_endpoint {
            if data.len() > HID_PACKET {
                return self.finish(urb.reply(EPIPE));
            }
            if !data.is_empty() {
                sink.frame(FrameType::UsbHidOut, &data);
            }
            urb.out_actual = data.len() as u32;
            self.finish(urb);
        } else if audio.is_some_and(|audio| address == audio.out_endpoint) {
            urb.kind = Kind::IsoOut;
            urb.data = data;
            if self.host == Host::Windows {
                self.apply_speaker_volume(&mut urb.data);
                urb.deliver_audio(sink);
            }
            self.finish_audio(urb, now);
        } else if audio.is_some_and(|audio| address == audio.in_endpoint) {
            urb.kind = Kind::IsoIn;
            self.finish_audio(urb, now);
        } else {
            self.finish(urb.reply(EPIPE));
        }
    }

    /// The speaker's two channels only; the other two are haptics.
    fn apply_speaker_volume(&self, pcm: &mut [u8]) {
        let gain = match (self.mute[0], self.volume[0]) {
            (0, volume) => 10f64.powf(f64::from(volume) / 256.0 / 20.0).min(1.0),
            _ => 0.0,
        };
        let gain = (gain * 32768.0 + 0.5) as i32;
        if gain == 32768 {
            return;
        }
        for frame in pcm.as_chunks_mut::<8>().0 {
            for sample in &mut frame.as_chunks_mut::<2>().0[..2] {
                *sample = (((i32::from(i16::from_le_bytes(*sample)) * gain) >> 15) as i16).to_le_bytes();
            }
        }
    }

    /// ECONNRESET means cancelled in time, so no reply follows. 0 means it
    /// completed; its reply goes out before this one.
    pub fn unlink(&mut self, seqnum: u32, target: u32) {
        let matches = |urb: &Urb| urb.kind != Kind::UnlinkReply && urb.seqnum == target;
        let cancelled = if let Some(index) = self.completions.iter().position(matches) {
            self.completions.remove(index);
            true
        } else if let Some(index) = self.pending_input.iter().position(matches) {
            self.pending_input.remove(index);
            true
        } else if let Some(index) = self.pending_features.iter().position(matches) {
            self.pending_features.remove(index);
            true
        } else {
            false
        };
        self.finish(Urb {
            kind: Kind::UnlinkReply,
            seqnum,
            dir_in: false,
            length: 0,
            packets: 0,
            status: if cancelled { ECONNRESET } else { 0 },
            out_actual: 0,
            delivered: false,
            data: Vec::new(),
            iso: Vec::new(),
            error_count: 0,
            start_frame: 0,
            ready: None,
            feature_id: 0,
            reply_limit: 0,
        });
    }

    fn control(&mut self, mut urb: Urb, setup: [u8; 8], data: &[u8], sink: &dyn FrameSink) {
        let [request_type, request, value_low, value_high, index_low, index_high, ..] = setup;
        let length = u16::from_le_bytes([setup[6], setup[7]]);
        urb.reply_limit = urb.length.min(length.into()) as usize;
        let class_interface = request_type & 0x60 == 0x20 && request_type & 0x1f == 1;
        let reply = if request_type & 0x60 == 0 {
            self.standard(request, [value_low, value_high], index_low, sink)
        } else if class_interface && index_low == self.profile.hid_interface {
            // GET_REPORT for a feature nobody asked for yet: the physical
            // controller answers. Queued first, so a fast reply finds it.
            if request == 0x01 && value_high == 3 && !self.features.contains_key(&value_low) {
                urb.feature_id = value_low;
                self.pending_features.push(urb);
                let [low, high] = length.to_le_bytes();
                sink.frame(FrameType::UsbFeatureGet, &[value_low, low, high]);
                return;
            }
            self.hid(request, [value_low, value_high], data, sink)
        } else if class_interface {
            let to_host = request_type & 0x80 != 0;
            self.audio_control(to_host, request, value_high, [index_low, index_high], data)
        } else {
            Err(EPIPE)
        };
        let urb = match reply {
            Err(status) => urb.reply(status),
            Ok(reply) if urb.dir_in => {
                let limit = urb.reply_limit;
                urb.with_data(&reply, limit)
            }
            Ok(_) => {
                urb.out_actual = data.len() as u32;
                urb
            }
        };
        self.finish(urb);
    }

    fn standard(&mut self, request: u8, value: [u8; 2], interface: u8, sink: &dyn FrameSink) -> Control {
        let profile = self.profile;
        let is_audio = |pick: fn(&crate::profile::Audio) -> u8| {
            profile.audio.as_ref().is_some_and(|audio| pick(audio) == interface)
        };
        let word = u16::from_le_bytes(value);
        match request {
            // GET_STATUS
            0x00 => Ok(vec![0, 0]),
            // CLEAR_FEATURE, SET_FEATURE, SET_ADDRESS
            0x01 | 0x03 | 0x05 => Ok(vec![]),
            0x06 => self.descriptor(value, interface),
            // GET_CONFIGURATION, SET_CONFIGURATION
            0x08 => Ok(vec![self.configuration]),
            0x09 if word <= 1 => {
                self.configuration = value[0];
                self.audio_out_alt = 0;
                self.audio_in_alt = 0;
                Ok(vec![])
            }
            // GET_INTERFACE
            0x0a if is_audio(|audio| audio.out_interface) => Ok(vec![self.audio_out_alt]),
            0x0a if is_audio(|audio| audio.in_interface) => Ok(vec![self.audio_in_alt]),
            0x0a if interface == profile.hid_interface => Ok(vec![0]),
            // SET_INTERFACE
            0x0b => {
                let kind = if interface == profile.hid_interface && word == 0 {
                    0
                } else if interface == profile.hid_interface || word > 1 {
                    return Err(EPIPE);
                } else if is_audio(|audio| audio.out_interface) {
                    self.audio_out_alt = value[0];
                    1
                } else if is_audio(|audio| audio.in_interface) {
                    self.audio_in_alt = value[0];
                    if self.host == Host::Windows {
                        // A new recording starts without old sound.
                        self.audio_in.clear();
                        self.audio_in_primed = false;
                    }
                    2
                } else {
                    return Err(EPIPE);
                };
                sink.frame(FrameType::UsbInterface, &[interface, value[0], kind, 0]);
                Ok(vec![])
            }
            _ => Err(EPIPE),
        }
    }

    fn descriptor(&self, [index, kind]: [u8; 2], interface: u8) -> Control {
        let profile = self.profile;
        let hid = |bytes: &[u8]| {
            let valid = interface == profile.hid_interface && !bytes.is_empty();
            if valid { Ok(bytes.to_vec()) } else { Err(EPIPE) }
        };
        match kind {
            0x01 => {
                let mut d = vec![18, 0x01, 0x00, 0x02];
                d.extend(profile.device_class);
                d.push(profile.max_packet_size0);
                for id in [profile.vendor_id, profile.product_id, profile.device_version] {
                    d.extend(id.to_le_bytes());
                }
                // Manufacturer and product strings, no serial, one configuration.
                d.extend([1, 2, 0, 1]);
                Ok(d)
            }
            0x02 => Ok(profile.configuration.to_vec()),
            0x03 => match index {
                0 => Ok(vec![4, 0x03, 0x09, 0x04]), // en-US
                1 => Ok(string_descriptor(profile.manufacturer)),
                2 => Ok(string_descriptor(profile.product)),
                _ => Err(EPIPE),
            },
            0x06 => Ok(vec![10, 0x06, 0x00, 0x02, 0, 0, 0, 64, 1, 0]),
            0x21 => hid(profile.hid),
            0x22 => hid(profile.hid_report),
            _ => Err(EPIPE),
        }
    }

    fn hid(&mut self, request: u8, [id, kind]: [u8; 2], data: &[u8], sink: &dyn FrameSink) -> Control {
        match request {
            // GET_REPORT; cached features only, control() handles the rest.
            0x01 => Ok(match self.features.get(&id) {
                Some(report) if kind == 3 => report.clone(),
                _ => {
                    let mut report = vec![0; HID_PACKET];
                    report[0] = id;
                    report
                }
            }),
            0x02 => Ok(vec![self.hid_idle]),
            0x03 => Ok(vec![self.hid_protocol]),
            // SET_REPORT
            // Windows sends the report ID with the data.
            0x09 if self.host == Host::Windows && matches!(kind, 2 | 3) && data.len() <= HID_PACKET => {
                if !data.is_empty() {
                    let frame = if kind == 2 { FrameType::UsbHidOut } else { FrameType::UsbFeatureSet };
                    sink.frame(frame, data);
                }
                Ok(vec![])
            }
            0x09 if kind == 3 && data.len() <= HID_PACKET => {
                if !data.is_empty() {
                    sink.frame(FrameType::UsbFeatureSet, &[&[id], data].concat());
                }
                Ok(vec![])
            }
            0x0a => {
                self.hid_idle = kind;
                Ok(vec![])
            }
            0x0b => {
                self.hid_protocol = id;
                Ok(vec![])
            }
            _ => Err(EPIPE),
        }
    }

    /// Mute and volume of the speaker and mic; Linux applies them itself.
    fn audio_control(
        &mut self, to_host: bool, request: u8, selector: u8, [interface, unit]: [u8; 2], data: &[u8],
    ) -> Control {
        const MUTE: u8 = 1;
        const VOLUME: u8 = 2;
        let audio = self.profile.audio.filter(|audio| audio.control_interface == interface).ok_or(EPIPE)?;
        let feature = match unit {
            unit if unit == audio.speaker_unit => 0,
            unit if unit == audio.mic_unit => 1,
            _ => return Err(EPIPE),
        };
        let volume = |value: i16| Ok(value.to_le_bytes().to_vec());
        let (minimum, step) =
            if self.host == Host::Windows { (WINDOWS_VOLUME_MIN, 1) } else { (VOLUME_MIN, 0x0100) };
        match (to_host, request, selector, data) {
            (true, 0x81, MUTE, _) => Ok(vec![self.mute[feature]]),
            (true, 0x81, VOLUME, _) => volume(self.volume[feature]),
            (true, 0x82, VOLUME, _) => volume(minimum),
            (true, 0x83, VOLUME, _) => volume(0),
            (true, 0x84, VOLUME, _) => volume(step),
            (false, 0x01, MUTE, [mute, ..]) => {
                self.mute[feature] = *mute;
                Ok(vec![])
            }
            (false, 0x01, VOLUME, [low, high, ..]) => {
                self.volume[feature] = i16::from_le_bytes([*low, *high]);
                Ok(vec![])
            }
            _ => Err(EPIPE),
        }
    }

    /// Fills a mic request, with silence for what has not arrived. The data
    /// is packed; the host spreads it to the packet offsets.
    fn fill_audio_in(&mut self, urb: &mut Urb) {
        self.audio_in_primed |= self.host == Host::Linux || self.audio_in.len() >= WINDOWS_MIC_PRIME;
        let primed = self.audio_in_primed;
        for packet in &mut urb.iso {
            if u64::from(packet.offset) + u64::from(packet.length) > u64::from(urb.length) {
                packet.status = EOVERFLOW;
                urb.error_count += 1;
                continue;
            }
            packet.actual = packet.length.min(AUDIO_IN_BYTES_PER_MS);
            let end = urb.data.len() + packet.actual as usize;
            let available = if primed { self.audio_in.len().min(packet.actual as usize) } else { 0 };
            if available < packet.actual as usize {
                self.audio_in_primed = false;
            }
            urb.data.extend(self.audio_in.drain(..available));
            urb.data.resize(end, 0);
        }
    }

    /// A frame from vdsd: input, a feature reply or mic audio.
    pub fn daemon_frame(&mut self, kind: FrameType, payload: &[u8], now: Instant) {
        let is_report = (1..=HID_PACKET).contains(&payload.len());
        match kind {
            FrameType::UsbHidIn if is_report => match self.pending_input.pop_front() {
                Some(urb) => {
                    let limit = urb.length as usize;
                    self.finish_input(urb.with_data(payload, limit), now);
                }
                // While the host is not polling, only the newest state counts.
                None => self.input = Some(payload.to_vec()),
            },
            FrameType::UsbFeatureReply if is_report => {
                self.features.insert(payload[0], payload.to_vec());
                let waiting = self.pending_features.extract_if(.., |urb| urb.feature_id == payload[0]);
                for urb in waiting.collect::<Vec<_>>() {
                    let limit = urb.reply_limit;
                    self.finish(urb.with_data(payload, limit));
                }
            }
            FrameType::UsbAudioIn => {
                self.audio_in.extend(payload);
                let excess = self.audio_in.len().saturating_sub(AUDIO_IN_QUEUE);
                self.audio_in.drain(..excess);
            }
            _ => {}
        }
    }
}

fn string_descriptor(text: &str) -> Vec<u8> {
    let mut out = vec![text.len() as u8 * 2 + 2, 0x03];
    out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    out
}
