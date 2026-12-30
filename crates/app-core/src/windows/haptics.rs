// SPDX-License-Identifier: AGPL-3.0-only
//! Turns stereo sound into haptics as the app does on Windows, and picks the
//! controller among the sound devices.

use crate::bridge::AudioHaptics;
use crate::protocol::HostPersonaMode;
use crate::settings::{BassFocus, HapticsAttack, HapticsRelease, HapticsResponse};

/// Quieter than this counts as silence, which must not buzz.
const SILENCE: f32 = 0.003;
const GATE_OPENING: f32 = 0.035;
const GATE_CLOSING: f32 = 0.004;
/// Avoids a click at the start.
const RAMP: f32 = 0.004;

pub struct Processor {
    filter: f32,
    gain: f32,
    /// Makes loud sounds stand out.
    punch: f32,
    attack: f32,
    release: f32,
    levels: [f32; 2],
    envelopes: [f32; 2],
    gate: f32,
    ramp: f32,
}

/// Rounds off what is louder than the haptics can be.
fn soften(value: f32) -> f32 {
    let x = value.clamp(-4.0, 4.0);
    (x * (27.0 + x * x) / (27.0 + 9.0 * x * x)).clamp(-1.0, 1.0)
}

impl Processor {
    pub fn new(config: &AudioHaptics) -> Self {
        let (filter, focus) = match config.bass_focus {
            BassFocus::Deep => (0.010_39, 1.35),
            BassFocus::Balanced => (0.020_74, 1.0),
            BassFocus::Punchy => (0.030_95, 1.12),
            BassFocus::Wide => (0.051_23, 0.92),
        };
        let (response, punch) = match config.response {
            HapticsResponse::Subtle => (0.68, 0.0),
            HapticsResponse::Balanced => (1.0, 1.5),
            HapticsResponse::Strong => (1.0, 3.0),
        };
        Self {
            filter,
            gain: f32::from(config.gain_percent.min(200)) / 100.0 * focus * response,
            punch,
            attack: match config.attack {
                HapticsAttack::Soft => 0.2,
                HapticsAttack::Balanced => 0.4,
                HapticsAttack::Fast => 0.65,
                HapticsAttack::Sharp => 0.9,
            },
            release: match config.release {
                HapticsRelease::Tight => 0.055,
                HapticsRelease::Balanced => 0.025,
                HapticsRelease::Smooth => 0.012,
                HapticsRelease::Long => 0.006,
            },
            levels: [0.0; 2],
            envelopes: [0.0; 2],
            gate: 0.0,
            ramp: 0.0,
        }
    }

    /// Four channels, the speaker's silent.
    pub fn frame(&mut self, stereo: [f32; 2]) -> [f32; 4] {
        for ((level, envelope), input) in self.levels.iter_mut().zip(&mut self.envelopes).zip(stereo) {
            *level += (input.clamp(-1.0, 1.0) - *level) * self.filter;
            let target = level.abs();
            let rate = if target > *envelope { self.attack } else { self.release };
            *envelope += (target - *envelope) * rate;
        }
        let audible = self.envelopes[0].max(self.envelopes[1]) > SILENCE;
        self.gate += if audible { (1.0 - self.gate) * GATE_OPENING } else { -self.gate * GATE_CLOSING };
        self.ramp = (self.ramp + RAMP).min(1.0);
        let gain = self.gain * self.gate * self.ramp;
        let [left, right] = [0, 1].map(|side| {
            soften(self.levels[side] * gain * (1.0 + self.punch * self.envelopes[side].min(1.0)))
        });
        [0.0, 0.0, left, right]
    }
}

const DUALSENSE: &str = "dualsense wireless controller";
const PICO: &str = "ds5 bridge";
const DS4: &str = "wireless controller";
const XBOX: &str = "xbox 360 controller for windows";

fn matches(device: &str, name: &str) -> bool {
    let device = device.to_lowercase();
    device.contains(name) && (name != DS4 || !device.contains(DUALSENSE))
}

/// Whether a sound device is a controller of ours, whatever it poses as.
pub fn is_bridge(device: &str) -> bool {
    [PICO, DUALSENSE, DS4, XBOX].iter().any(|name| matches(device, name))
}

/// Which sound device is the controller that poses as `persona`.
pub fn find_output<T>(devices: &[(T, String)], persona: HostPersonaMode) -> Option<&T> {
    let names: &[&str] = match persona {
        HostPersonaMode::DualSense => &[DUALSENSE, PICO],
        HostPersonaMode::Ds4 => &[DS4],
        HostPersonaMode::Xbox => &[XBOX],
    };
    names.iter().find_map(|name| devices.iter().find(|(_, device)| matches(device, name))).map(|(id, _)| id)
}

/// The controller's microphone rather than another input it has.
pub fn find_mic<T>(devices: &[(T, String)]) -> Option<&T> {
    [PICO, DUALSENSE, DS4, XBOX].iter().find_map(|name| {
        let mut found = devices.iter().filter(|(_, device)| device.to_lowercase().contains(name));
        let is_mic = |device: &str| {
            let device = device.to_lowercase();
            device.contains("microphone") || device.contains("headset")
        };
        let first = found.clone().next();
        found.find(|(_, device)| is_mic(device)).or(first)
    }).map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::HapticsSource;

    fn config() -> AudioHaptics {
        AudioHaptics {
            source: HapticsSource::SystemAudio,
            gain_percent: 100,
            bass_focus: BassFocus::Balanced,
            response: HapticsResponse::Balanced,
            attack: HapticsAttack::Balanced,
            release: HapticsRelease::Balanced,
            persona: HostPersonaMode::DualSense,
        }
    }

    /// How strong a tone is felt after a while.
    fn strength(config: &AudioHaptics, frequency: f32, level: f32) -> f32 {
        let mut processor = Processor::new(config);
        let frames = (0..48_000).map(|frame| {
            let sample = (std::f32::consts::TAU * frequency * frame as f32 / 48_000.0).sin() * level;
            let [front_left, front_right, left, right] = processor.frame([sample, 0.0]);
            assert_eq!([front_left, front_right, right], [0.0; 3]);
            left.abs()
        });
        frames.skip(24_000).fold(0.0, f32::max)
    }

    #[test]
    fn follows_the_bass() {
        let bass = strength(&config(), 60.0, 0.5);
        assert!(bass > 0.4 && bass <= 1.0, "{bass}");
        assert!(strength(&config(), 5_000.0, 0.5) < bass / 10.0);
        assert!(strength(&config(), 60.0, 0.002) < 0.000_1);
        let strong = AudioHaptics { gain_percent: 200, response: HapticsResponse::Strong, ..config() };
        assert!(strength(&strong, 60.0, 0.5) > bass);
        assert_eq!(strength(&AudioHaptics { gain_percent: 0, ..config() }, 60.0, 0.5), 0.0);
    }

    #[test]
    fn starts_softly_and_takes_anything() {
        let mut processor = Processor::new(&config());
        assert!(processor.frame([1.0, 1.0])[2].abs() < 0.001);
        for _ in 0..10_000 {
            assert!(processor.frame([50.0, -50.0]).iter().all(|sample| sample.abs() <= 1.0));
        }
    }

    #[test]
    fn devices() {
        let named = |names: &[&str]| -> Vec<_> { names.iter().enumerate().map(|(id, name)| (id, name.to_string())).collect() };
        let devices = named(&["Speakers (Realtek)", "Speakers (DualSense Wireless Controller)", "Speakers (Wireless Controller)"]);
        assert_eq!(find_output(&devices, HostPersonaMode::DualSense), Some(&1));
        assert_eq!(find_output(&devices, HostPersonaMode::Ds4), Some(&2));
        assert_eq!(find_output(&devices, HostPersonaMode::Xbox), None);
        assert!(!is_bridge(&devices[0].1) && is_bridge(&devices[1].1) && is_bridge(&devices[2].1));
        let inputs = named(&["Line (DualSense Wireless Controller)", "Headset Microphone (DualSense Wireless Controller)", "Microphone"]);
        assert_eq!(find_mic(&inputs), Some(&1));
        assert_eq!(find_mic(&named(&["Microphone (Webcam)"])), None);
    }
}
