// SPDX-License-Identifier: MIT
//! The few libopus calls vdsd needs.

use crate::*;
use std::ffi::{CStr, c_char, c_int};
use std::fmt;
use std::ptr::NonNull;

#[cfg(windows)]
use opusic_sys as _;

pub const SPEAKER_OPUS_FRAMES: usize = 480;
pub const MIC_OPUS_FRAMES: usize = 480;
const SPEAKER_BITRATE: c_int = (SPEAKER_OPUS_SIZE * 8 * 100) as c_int;

const APPLICATION_AUDIO: c_int = 2049;
const AUTO: c_int = -1000;
const FRAMESIZE_10_MS: c_int = 5003;
const SET_BITRATE: c_int = 4002;
const SET_VBR: c_int = 4006;
const SET_COMPLEXITY: c_int = 4010;
const SET_FORCE_CHANNELS: c_int = 4022;
const SET_EXPERT_FRAME_DURATION: c_int = 4040;

#[repr(C)]
struct RawEncoder {
    _private: [u8; 0],
}
#[repr(C)]
struct RawDecoder {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn opus_strerror(error: c_int) -> *const c_char;
    fn opus_encoder_create(rate: i32, ch: c_int, app: c_int, err: *mut c_int) -> *mut RawEncoder;
    fn opus_encoder_destroy(encoder: *mut RawEncoder);
    fn opus_encoder_ctl(encoder: *mut RawEncoder, request: c_int, ...) -> c_int;
    fn opus_encode(e: *mut RawEncoder, pcm: *const i16, n: c_int, out: *mut u8, max: i32) -> i32;
    fn opus_decoder_create(rate: i32, ch: c_int, err: *mut c_int) -> *mut RawDecoder;
    fn opus_decoder_destroy(decoder: *mut RawDecoder);
    fn opus_decode(
        d: *mut RawDecoder, data: *const u8, len: i32, pcm: *mut i16, n: c_int, fec: c_int,
    ) -> c_int;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusError {
    pub call: &'static str,
    pub code: i32,
}

impl fmt::Display for OpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // SAFETY: opus_strerror returns a static string for any code.
        let text = unsafe { CStr::from_ptr(opus_strerror(self.code)) };
        write!(f, "{} failed: {}", self.call, text.to_string_lossy())
    }
}

impl std::error::Error for OpusError {}

fn check(call: &'static str, code: i32) -> Result<i32, OpusError> {
    if code < 0 { Err(OpusError { call, code }) } else { Ok(code) }
}

/// Stereo 48 kHz encoder filling the controller's fixed 200-byte block.
pub struct SpeakerOpus {
    raw: NonNull<RawEncoder>,
    mono: bool,
}

// SAFETY: libopus state has no thread affinity; methods take &mut self.
unsafe impl Send for SpeakerOpus {}

impl SpeakerOpus {
    pub fn new() -> Result<Self, OpusError> {
        let mut error = 0;
        // SAFETY: valid arguments; null is handled below.
        let raw = unsafe {
            opus_encoder_create(
                AUDIO_SAMPLE_RATE as i32, SPEAKER_CHANNELS as c_int, APPLICATION_AUDIO, &mut error,
            )
        };
        let raw = NonNull::new(raw).ok_or(OpusError { call: "opus_encoder_create", code: error })?;
        let mut encoder = Self { raw, mono: false };
        encoder.ctl("OPUS_SET_VBR", SET_VBR, 0)?;
        // The slot fixes the bitrate, so effort is the quality lever.
        encoder.ctl("OPUS_SET_COMPLEXITY", SET_COMPLEXITY, 10)?;
        encoder.ctl("OPUS_SET_EXPERT_FRAME_DURATION", SET_EXPERT_FRAME_DURATION, FRAMESIZE_10_MS)?;
        encoder.ctl("OPUS_SET_BITRATE", SET_BITRATE, SPEAKER_BITRATE)?;
        Ok(encoder)
    }

    fn ctl(&mut self, call: &'static str, request: c_int, value: c_int) -> Result<(), OpusError> {
        // SAFETY: every request used here takes one opus_int32.
        check(call, unsafe { opus_encoder_ctl(self.raw.as_ptr(), request, value) }).map(drop)
    }

    /// The built-in speaker is one driver, so mono gives it all the bits.
    pub fn set_mono(&mut self, mono: bool) -> Result<(), OpusError> {
        if mono != self.mono {
            self.ctl("OPUS_SET_FORCE_CHANNELS", SET_FORCE_CHANNELS, if mono { 1 } else { AUTO })?;
            self.mono = mono;
        }
        Ok(())
    }

    pub fn encode(
        &mut self,
        pcm: &[i16; SPEAKER_OPUS_FRAMES * SPEAKER_CHANNELS],
    ) -> Result<SpeakerChunk, OpusError> {
        let mut chunk = [0; SPEAKER_OPUS_SIZE];
        // SAFETY: `pcm` holds 480 stereo frames and `chunk` its stated size.
        let bytes = check("opus_encode", unsafe {
            opus_encode(
                self.raw.as_ptr(), pcm.as_ptr(), SPEAKER_OPUS_FRAMES as c_int,
                chunk.as_mut_ptr(), chunk.len() as i32,
            )
        })?;
        chunk[bytes as usize..].fill(0);
        Ok(chunk)
    }
}

impl Drop for SpeakerOpus {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create, destroyed once.
        unsafe { opus_encoder_destroy(self.raw.as_ptr()) }
    }
}

/// Decodes the controller's mono mic stream.
pub struct MicAudioDecoder {
    raw: NonNull<RawDecoder>,
}

// SAFETY: as for SpeakerOpus.
unsafe impl Send for MicAudioDecoder {}

impl MicAudioDecoder {
    pub fn new() -> Result<Self, OpusError> {
        let mut error = 0;
        // SAFETY: valid arguments; null is handled below.
        let raw = unsafe { opus_decoder_create(AUDIO_SAMPLE_RATE as i32, 1, &mut error) };
        NonNull::new(raw)
            .map(|raw| Self { raw })
            .ok_or(OpusError { call: "opus_decoder_create", code: error })
    }

    /// Stereo S16LE with the mic on the right channel, as the USB device has it.
    pub fn decode(&mut self, payload: &[u8; MIC_OPUS_SIZE]) -> Result<Vec<u8>, OpusError> {
        let mut mono = [0i16; MIC_OPUS_FRAMES];
        // SAFETY: both buffers are valid for the sizes passed.
        let frames = check("opus_decode", unsafe {
            opus_decode(
                self.raw.as_ptr(), payload.as_ptr(), payload.len() as i32,
                mono.as_mut_ptr(), mono.len() as c_int, 0,
            )
        })?;
        Ok(mono[..frames as usize]
            .iter()
            .flat_map(|sample| {
                let [low, high] = sample.to_le_bytes();
                [0, 0, low, high]
            })
            .collect())
    }
}

impl Drop for MicAudioDecoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { opus_decoder_destroy(self.raw.as_ptr()) }
    }
}
