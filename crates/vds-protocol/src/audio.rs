// SPDX-License-Identifier: MIT
//! Speaker and haptics processing from USB PCM, and the mic level.

use crate::opus::{OpusError, SPEAKER_OPUS_FRAMES, SpeakerOpus};
use crate::*;
use std::f64::consts::PI;

const PCM_FRAME_SIZE: usize = AUDIO_CHANNELS * 2;
const HAPTICS_FRAMES: usize = HAPTICS_SAMPLE_SIZE / SPEAKER_CHANNELS;
const HAPTICS_DECIMATION: usize = AUDIO_SAMPLE_RATE / HAPTICS_SAMPLE_RATE;

fn to_i16(sample: f32) -> i16 {
    sample.round_ties_even().clamp(-32768.0, 32767.0) as i16
}

/// Modified Bessel function of the first kind, order 0 (Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..32 {
        let half = x / (2.0 * f64::from(k));
        term *= half * half;
        sum += term;
    }
    sum
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Streaming band-limited stereo resampler (windowed-sinc polyphase FIR).
/// History carries across windows, so joins stay continuous; the output lags
/// by `half_taps` input frames. Equal frame counts pass through untouched.
pub struct BandlimitedResampler {
    input_frames: usize,
    output_frames: usize,
    taps_per_phase: usize,
    phase_divisor: usize,
    taps: Vec<f32>,
    /// History followed by the current window, interleaved stereo.
    frames: Vec<f32>,
}

impl BandlimitedResampler {
    /// `cutoff` is a fraction of the lower of the two Nyquist rates.
    pub fn new(
        input_frames: usize, output_frames: usize, half_taps: usize, cutoff: f64, beta: f64,
    ) -> Self {
        let taps_per_phase = 2 * half_taps;
        let mut this = Self {
            input_frames,
            output_frames,
            taps_per_phase,
            phase_divisor: 1,
            taps: Vec::new(),
            frames: vec![0.0; (taps_per_phase + input_frames) * SPEAKER_CHANNELS],
        };
        if input_frames == output_frames {
            return this;
        }
        let half = half_taps as f64;
        let cutoff_in = cutoff * (output_frames as f64 / input_frames as f64).min(1.0);
        // Output positions fall on gcd-spaced phases.
        this.phase_divisor = gcd(input_frames, output_frames);
        for phase in 0..output_frames / this.phase_divisor {
            let fraction = (phase * this.phase_divisor) as f64 / output_frames as f64;
            let mut sum = 0.0;
            let row: Vec<f32> = (0..taps_per_phase)
                .map(|tap| {
                    let x = tap as f64 - (half - 1.0) - fraction;
                    let arg = cutoff_in * x;
                    let sinc = if arg == 0.0 { 1.0 } else { (PI * arg).sin() / (PI * arg) };
                    let r = x / half;
                    let window = if r.abs() < 1.0 {
                        bessel_i0(beta * (1.0 - r * r).sqrt()) / bessel_i0(beta)
                    } else {
                        0.0
                    };
                    let weight = cutoff_in * sinc * window;
                    sum += weight;
                    weight as f32
                })
                .collect();
            // Unity DC gain.
            this.taps.extend(row.into_iter().map(|tap| (f64::from(tap) / sum) as f32));
        }
        this
    }

    /// `input` holds `input_frames` stereo frames, `output` `output_frames`.
    pub fn process(&mut self, input: &[i16], output: &mut [f32]) {
        let samples = self.input_frames * SPEAKER_CHANNELS;
        let input = &input[..samples];
        if self.input_frames == self.output_frames {
            for (out, sample) in output.iter_mut().zip(input) {
                *out = f32::from(*sample);
            }
            return;
        }
        let taps = self.taps_per_phase;
        for (slot, sample) in self.frames[taps * SPEAKER_CHANNELS..].iter_mut().zip(input) {
            *slot = f32::from(*sample);
        }
        for (frame, out) in output.as_chunks_mut::<SPEAKER_CHANNELS>().0.iter_mut().enumerate() {
            let position = frame * self.input_frames;
            // Delayed by half_taps so every tap is already buffered.
            let first = position / self.output_frames + 1;
            let phase = (position % self.output_frames) / self.phase_divisor;
            let row = &self.taps[phase * taps..][..taps];
            let window = &self.frames[first * SPEAKER_CHANNELS..][..taps * SPEAKER_CHANNELS];
            let (mut left, mut right) = (0.0f32, 0.0f32);
            for (tap, frame) in row.iter().zip(window.as_chunks::<SPEAKER_CHANNELS>().0) {
                left += tap * frame[0];
                right += tap * frame[1];
            }
            out[0] = left;
            out[1] = right;
        }
        self.frames.copy_within(samples.., 0);
    }
}

/// HD haptics: a window to 32 frames at 3 kHz, 8-bit, with first-order noise
/// shaping (silence stays exactly zero).
pub struct HapticsResampler {
    resampler: BandlimitedResampler,
    gain: f32,
    error: [f32; SPEAKER_CHANNELS],
}

impl HapticsResampler {
    pub fn new(input_frames: usize) -> Self {
        Self {
            resampler: BandlimitedResampler::new(input_frames, HAPTICS_FRAMES, 128, 0.85, 7.0),
            gain: 1.0,
            error: [0.0; SPEAKER_CHANNELS],
        }
    }

    pub fn set_gain_percent(&mut self, percent: u16) {
        self.gain = f32::from(percent.min(1000)) / 100.0;
    }

    pub fn process(&mut self, input: &[i16]) -> HapticsChunk {
        let mut resampled = [0.0f32; HAPTICS_SAMPLE_SIZE];
        self.resampler.process(input, &mut resampled);
        std::array::from_fn(|i| {
            let error = &mut self.error[i % SPEAKER_CHANNELS];
            let wanted = resampled[i] * self.gain / 256.0 - *error;
            let quantized = wanted.round_ties_even().clamp(-128.0, 127.0);
            *error = (quantized - wanted).clamp(-1.0, 1.0);
            quantized as i8
        })
    }
}

/// How hard the limiter worked while sound played.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpeakerLimiterStats {
    pub reduction_db_sum: f64,
    pub frames: u64,
    pub max_reduction_db: f32,
}

impl SpeakerLimiterStats {
    pub fn average_db(&self) -> f32 {
        if self.frames > 0 { (self.reduction_db_sum / self.frames as f64) as f32 } else { 0.0 }
    }

    pub fn merge(&mut self, other: &Self) {
        self.reduction_db_sum += other.reduction_db_sum;
        self.frames += other.frames;
        self.max_reduction_db = self.max_reduction_db.max(other.max_reduction_db);
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: [f32; SPEAKER_CHANNELS],
    z2: [f32; SPEAKER_CHANNELS],
}

impl Biquad {
    /// Transposed direct form II.
    fn run(&mut self, x: f32, channel: usize) -> f32 {
        let y = self.b0 * x + self.z1[channel];
        self.z1[channel] = self.b1 * x - self.a1 * y + self.z2[channel];
        self.z2[channel] = self.b2 * x - self.a2 * y;
        y
    }
}

pub const DEFAULT_SPEAKER_BOOST_DB: f32 = 6.0;
pub const MAX_SPEAKER_BOOST_DB: f32 = 18.0;
const LOOKAHEAD: usize = 48;

/// Loudness for the built-in speaker: high-pass, boost and a look-ahead peak
/// limiter, then the companion volume on a cubic curve.
pub struct SpeakerEnhancer {
    boost_db: f32,
    gain: f32,
    high_pass: [Biquad; 2],
    limiter_gain: f32,
    ring_pos: usize,
    required_gain: [f32; LOOKAHEAD],
    min_gain: [f32; LOOKAHEAD],
    delay: [[f32; SPEAKER_CHANNELS]; LOOKAHEAD - 1],
    delay_pos: usize,
    volume_target: f32,
    volume: f32,
    stats: SpeakerLimiterStats,
}

impl Default for SpeakerEnhancer {
    fn default() -> Self {
        Self {
            boost_db: 0.0,
            gain: 1.0,
            high_pass: Default::default(),
            limiter_gain: 1.0,
            ring_pos: 0,
            required_gain: [0.0; LOOKAHEAD],
            min_gain: [0.0; LOOKAHEAD],
            delay: [[0.0; SPEAKER_CHANNELS]; LOOKAHEAD - 1],
            delay_pos: 0,
            volume_target: 1.0,
            volume: 1.0,
            stats: Default::default(),
        }
    }
}

impl SpeakerEnhancer {
    /// 0 (or less) bypasses the processing.
    pub fn set_boost_db(&mut self, boost_db: f32) {
        let boost_db = boost_db.clamp(0.0, MAX_SPEAKER_BOOST_DB);
        if boost_db == self.boost_db {
            return;
        }
        let was_active = self.boost_db > 0.0;
        self.boost_db = boost_db;
        self.gain = 10f32.powf(boost_db / 20.0);
        if !was_active && boost_db > 0.0 {
            self.reset();
        }
    }

    pub fn set_volume_percent(&mut self, percent: u16) {
        let level = f32::from(percent.min(100)) / 100.0;
        self.volume_target = level * level * level;
    }

    /// Volume 0, once the fade to it is over.
    fn is_muted(&self) -> bool {
        self.volume_target == 0.0 && self.volume < 1e-4
    }

    /// The limiter activity since the last call.
    pub fn take_limiter_stats(&mut self) -> SpeakerLimiterStats {
        std::mem::take(&mut self.stats)
    }

    fn reset(&mut self) {
        // 4th-order Butterworth high-pass at 200 Hz (RBJ cookbook).
        let w0 = 2.0 * PI * 200.0 / AUDIO_SAMPLE_RATE as f64;
        for (stage, q) in self.high_pass.iter_mut().zip([0.54119610, 1.30656296]) {
            let alpha = w0.sin() / (2.0 * q);
            let cosw = w0.cos();
            let a0 = 1.0 + alpha;
            let b0 = ((1.0 + cosw) / 2.0 / a0) as f32;
            *stage = Biquad {
                b0,
                b1: (-(1.0 + cosw) / a0) as f32,
                b2: b0,
                a1: (-2.0 * cosw / a0) as f32,
                a2: ((1.0 - alpha) / a0) as f32,
                ..Default::default()
            };
        }
        self.limiter_gain = 1.0;
        self.required_gain.fill(1.0);
        self.min_gain.fill(1.0);
        self.delay.fill([0.0; SPEAKER_CHANNELS]);
        self.ring_pos = 0;
        self.delay_pos = 0;
    }

    /// In place, interleaved stereo.
    pub fn process(&mut self, samples: &mut [i16]) {
        let rate = AUDIO_SAMPLE_RATE as f32;
        // ~10 ms ramp so slider moves don't click.
        let ramp = 1.0 - (-1.0 / (0.010f32 * rate)).exp();
        if self.boost_db <= 0.0 {
            if self.volume == 1.0 && self.volume_target == 1.0 {
                return;
            }
            for frame in samples.as_chunks_mut::<SPEAKER_CHANNELS>().0 {
                self.volume += (self.volume_target - self.volume) * ramp;
                for sample in frame {
                    *sample = to_i16(f32::from(*sample) * self.volume);
                }
            }
            if (self.volume - self.volume_target).abs() < 1e-4 {
                self.volume = self.volume_target;
            }
            return;
        }
        // -1 dBFS leaves margin for the Opus encode.
        const CEILING: f32 = 0.891 * 32767.0;
        let release = 1.0 - (-1.0 / (0.080f32 * rate)).exp();

        for frame in samples.as_chunks_mut::<SPEAKER_CHANNELS>().0 {
            let mut boosted = [0.0f32; SPEAKER_CHANNELS];
            let mut peak = 0.0f32;
            for (channel, slot) in boosted.iter_mut().enumerate() {
                let mut x = f32::from(frame[channel]);
                for stage in &mut self.high_pass {
                    x = stage.run(x, channel);
                }
                *slot = x * self.gain;
                peak = peak.max(slot.abs());
            }

            // The windowed minimum, then its box average, reaches each peak's
            // required gain exactly when the peak leaves the delay line.
            self.required_gain[self.ring_pos] = if peak > CEILING { CEILING / peak } else { 1.0 };
            self.min_gain[self.ring_pos] =
                self.required_gain.iter().copied().fold(f32::INFINITY, f32::min);
            let average =
                self.min_gain.iter().fold(0.0f32, |sum, gain| sum + gain) / LOOKAHEAD as f32;
            self.ring_pos = (self.ring_pos + 1) % LOOKAHEAD;
            self.limiter_gain = if average < self.limiter_gain {
                average
            } else {
                self.limiter_gain + (average - self.limiter_gain) * release
            };
            // Only frames with sound, so silence does not dilute the average.
            if peak > 32.0 * self.gain {
                let reduction =
                    if self.limiter_gain < 1.0 { -20.0 * self.limiter_gain.log10() } else { 0.0 };
                self.stats.reduction_db_sum += f64::from(reduction);
                self.stats.frames += 1;
                self.stats.max_reduction_db = self.stats.max_reduction_db.max(reduction);
            }
            self.volume += (self.volume_target - self.volume) * ramp;
            let output_gain = self.limiter_gain * self.volume;

            let delayed = std::mem::replace(&mut self.delay[self.delay_pos], boosted);
            for (sample, value) in frame.iter_mut().zip(delayed) {
                *sample = to_i16(value * output_gain);
            }
            self.delay_pos = (self.delay_pos + 1) % (LOOKAHEAD - 1);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioChunk {
    pub haptics: HapticsChunk,
    pub speaker: SpeakerChunk,
    pub has_haptics_signal: bool,
    pub has_speaker_signal: bool,
}

impl AudioChunk {
    pub fn has_signal(&self) -> bool {
        self.has_haptics_signal || self.has_speaker_signal
    }
}

/// Spots rumble that a game also sends to the speaker channels, where it only
/// buzzes (Final Fantasy VII Remake does). Music that was copied to all four
/// channels has treble, so it counts as sound until the stream falls silent.
#[derive(Default)]
struct RumbleCopy {
    treble_windows: u8,
    is_sound: bool,
    silent_windows: u16,
}

impl RumbleCopy {
    /// Energy of the sample-to-sample change over the total energy. A 500 Hz
    /// tone has 0.0043; full-scale rumble only gets there for single windows.
    const TREBLE_RATIO: f64 = 0.004;
    /// Game rumble reached 4, music all of them.
    const SOUND_WINDOWS: u8 = 8;
    /// Quieter windows (mean square) say little about their content.
    const MIN_POWER: f64 = 60.0 * 60.0;
    /// About 2 s.
    const RESET_WINDOWS: u16 = 188;

    /// Whether this window's speaker signal is only a copy of the rumble.
    fn check(&mut self, speaker: &[i16], haptics: &[i16]) -> bool {
        if speaker.iter().all(|sample| *sample == 0) {
            self.silent_windows = self.silent_windows.saturating_add(1);
            if self.silent_windows >= Self::RESET_WINDOWS {
                *self = Self::default();
            }
            return false;
        }
        self.silent_windows = 0;
        if speaker != haptics {
            return false;
        }
        let square = |value: i32| f64::from(value) * f64::from(value);
        let energy: f64 = speaker.iter().map(|sample| square((*sample).into())).sum();
        if energy > Self::MIN_POWER * speaker.len() as f64 {
            let next = speaker.iter().skip(SPEAKER_CHANNELS);
            let change: f64 =
                speaker.iter().zip(next).map(|(a, b)| square(i32::from(*b) - i32::from(*a))).sum();
            self.treble_windows = if change > Self::TREBLE_RATIO * energy {
                (self.treble_windows + 1).min(Self::SOUND_WINDOWS)
            } else {
                self.treble_windows.saturating_sub(1)
            };
            self.is_sound |= self.treble_windows == Self::SOUND_WINDOWS;
        }
        !self.is_sound
    }
}

/// Turns the 4-channel USB stream (speaker L/R, haptics L/R) into chunks.
pub struct PcmAudioExtractor {
    pub enhancer: SpeakerEnhancer,
    pub haptics: HapticsResampler,
    speaker_resampler: BandlimitedResampler,
    encoder: SpeakerOpus,
    rumble_copy: RumbleCopy,
    window_frames: usize,
    pending: Vec<u8>,
    speaker_pcm: Vec<i16>,
    haptics_pcm: Vec<i16>,
}

impl PcmAudioExtractor {
    /// Panics unless `window_frames` is a multiple of 16 in 16..=512.
    pub fn new(window_frames: usize) -> Result<Self, OpusError> {
        assert!(
            (1..=PCM_WINDOW_FRAMES).contains(&window_frames)
                && window_frames.is_multiple_of(HAPTICS_DECIMATION),
            "unsupported speaker input frame window"
        );
        Ok(Self {
            enhancer: Default::default(),
            haptics: HapticsResampler::new(window_frames),
            // Flat to ~18 kHz, ~80 dB down by 22.5 kHz for 512 -> 480.
            speaker_resampler: BandlimitedResampler::new(
                window_frames, SPEAKER_OPUS_FRAMES, 32, 0.9, 8.0,
            ),
            encoder: SpeakerOpus::new()?,
            rumble_copy: Default::default(),
            window_frames,
            pending: Vec::with_capacity(PCM_FRAME_SIZE),
            speaker_pcm: Vec::with_capacity(window_frames * SPEAKER_CHANNELS),
            haptics_pcm: Vec::with_capacity(window_frames * SPEAKER_CHANNELS),
        })
    }

    pub fn set_speaker_mono(&mut self, mono: bool) -> Result<(), OpusError> {
        self.encoder.set_mono(mono)
    }

    pub fn push_usb_audio(&mut self, mut pcm: &[u8]) -> Result<Vec<AudioChunk>, OpusError> {
        let mut chunks = Vec::new();
        if !self.pending.is_empty() {
            let take = pcm.len().min(PCM_FRAME_SIZE - self.pending.len());
            self.pending.extend_from_slice(&pcm[..take]);
            pcm = &pcm[take..];
            if self.pending.len() < PCM_FRAME_SIZE {
                return Ok(chunks);
            }
            let frame: [u8; PCM_FRAME_SIZE] = self.pending[..].try_into().unwrap();
            self.pending.clear();
            chunks.extend(self.push_frame(&frame)?);
        }
        let (frames, rest) = pcm.as_chunks::<PCM_FRAME_SIZE>();
        for frame in frames {
            chunks.extend(self.push_frame(frame)?);
        }
        self.pending.extend_from_slice(rest);
        Ok(chunks)
    }

    fn push_frame(&mut self, f: &[u8; PCM_FRAME_SIZE]) -> Result<Option<AudioChunk>, OpusError> {
        let sample = |channel: usize| i16::from_le_bytes([f[channel * 2], f[channel * 2 + 1]]);
        self.speaker_pcm.extend([sample(0), sample(1)]);
        self.haptics_pcm.extend([sample(2), sample(3)]);
        if self.speaker_pcm.len() < self.window_frames * SPEAKER_CHANNELS {
            return Ok(None);
        }
        let has_haptics_signal = self.haptics_pcm.iter().any(|s| *s != 0);
        if self.rumble_copy.check(&self.speaker_pcm, &self.haptics_pcm) {
            self.speaker_pcm.fill(0);
        }
        // A muted speaker needs no speaker packets.
        let has_speaker_signal =
            !self.enhancer.is_muted() && self.speaker_pcm.iter().any(|s| *s != 0);
        let haptics = self.haptics.process(&self.haptics_pcm);
        self.enhancer.process(&mut self.speaker_pcm);
        let mut resampled = [0.0f32; SPEAKER_OPUS_FRAMES * SPEAKER_CHANNELS];
        self.speaker_resampler.process(&self.speaker_pcm, &mut resampled);
        self.speaker_pcm.clear();
        self.haptics_pcm.clear();
        let speaker = self.encoder.encode(&resampled.map(to_i16))?;
        Ok(Some(AudioChunk { haptics, speaker, has_haptics_signal, has_speaker_signal }))
    }
}

/// Applies the companion mic level (cubic curve) to S16LE in place. Returns
/// the peak after scaling, in permille of full scale.
pub fn scale_mic_pcm(pcm: &mut [u8], volume_percent: u16, muted: bool) -> u16 {
    let level = (f32::from(volume_percent) / 100.0).clamp(0.0, 1.0);
    let gain = if muted { 0.0 } else { level * level * level };
    let mut peak = 0;
    for bytes in pcm.as_chunks_mut::<2>().0 {
        // Rounds halves away from zero, unlike the speaker path.
        let scaled = (f32::from(i16::from_le_bytes(*bytes)) * gain).round() as i16;
        peak = peak.max(i32::from(scaled).abs());
        *bytes = scaled.to_le_bytes();
    }
    (peak * 1000 / 32768) as u16
}
