// SPDX-License-Identifier: MIT
//! Ported from the vds C++ unit tests; these run without the C++ sources.
use vds_protocol::{audio::*, pacing::*, packet::*, state::*, trigger::*, *};

fn output_report(fields: &[(usize, u8)]) -> [u8; 48] {
    let mut report = [0; 48];
    report[0] = 2;
    for (offset, value) in fields {
        report[1 + offset] = *value;
    }
    report
}

#[test]
fn slope_effect_encodes_and_scales() {
    let effect = CompanionTriggerEffect {
        mode: 5, start_percent: 20, end_percent: 90, force_percent: 10, end_force_percent: 100,
        ..Default::default()
    };
    let slope = encode_companion_trigger_effect(&effect);
    assert_eq!(slope[..4], [0x22, 0x04, 0x02, 0x38]);
    let mut half = slope;
    scale_trigger_effect(&mut half, 50);
    assert_eq!(half[..4], [0x22, 0x04, 0x02, 0x18]);
    let mut none = slope;
    scale_trigger_effect(&mut none, 0);
    assert_eq!(none, [5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn speaker_gain_applies_only_while_streaming() {
    let mut state = DsOutputState::default();
    let idle = state.state()[37];
    state.set_companion_overrides(CompanionOverrides { speaker_gain_level: 6, ..Default::default() });
    assert_eq!(state.state()[37], idle);
    state.set_audio_out_stream_active(true, false);
    assert_eq!(state.state()[37], 6);
    assert_eq!(state.state()[7] & 0x30, 0x30);
}

#[test]
fn host_cannot_mute_an_open_mic() {
    let mut state = DsOutputState::default();
    state.build_bt_mic_state_report(true, false);
    assert!(state.apply_usb_output_report(&output_report(&[(0, 0x40), (1, 0x02), (9, 0x10)])));
    assert_eq!(state.state()[9] & 0x10, 0);
    assert_ne!(state.state()[6], 0);
    state.build_bt_mic_state_report(false, true);
    assert_ne!(state.state()[9] & 0x10, 0);
}

#[test]
fn rumble_mode_follows_the_setting_but_stops_pass_through() {
    let mut state = DsOutputState::default();
    let modes = |s: &DsState| (s[0] & 1, s[38] & 0x0c);
    assert!(state.apply_usb_output_report(&output_report(&[(0, 3), (2, 200), (3, 100)])));
    assert_eq!(modes(state.state()), (0, 0x0c));
    state.set_companion_overrides(CompanionOverrides { classic_rumble_v1: true, ..Default::default() });
    assert_eq!(modes(state.state()), (1, 0));
    assert!(state.apply_usb_output_report(&output_report(&[(0, 2), (38, 4)])));
    assert_eq!(modes(state.state()), (0, 4));
}

#[test]
fn audio_packets_never_touch_the_mic() {
    let state: DsState = [0xff; DS_STATE_SIZE];
    let packet = HapticsPacketBuilder::default().build_packet(&[0; 64], &[0; 200], &state, false, false);
    assert_eq!(packet[13] & 0x40, 0);
    assert_eq!(packet[14] & 0x03, 0);
    assert_eq!((packet[19], packet[21], packet[22]), (0, 0, 0));
    let previous = [0x11; DS_STATE_SIZE];
    assert_eq!(state_after_audio_packet(Some(&previous), &state)[9], 0x11);
}

#[test]
fn mono_switches_without_restarting() {
    let mut extractor = PcmAudioExtractor::new(PCM_WINDOW_FRAMES).unwrap();
    let mut frame = 0;
    for mono in [false, true, false] {
        extractor.set_speaker_mono(mono).unwrap();
        for _ in 0..5 {
            let mut pcm = Vec::new();
            for _ in 0..PCM_WINDOW_FRAMES {
                let t = f64::from(frame) / 48_000.0 * std::f64::consts::TAU;
                frame += 1;
                for hz in [440.0, 660.0] {
                    pcm.extend((((t * hz).sin() * 8000.0) as i16).to_le_bytes());
                }
                pcm.extend([0; 4]);
            }
            let chunks = extractor.push_usb_audio(&pcm).unwrap();
            assert_eq!(chunks.len(), 1);
            // Opus TOC bit 2: stereo.
            assert_eq!(chunks[0].speaker[0] & 0x04 == 0, mono);
        }
    }
}

#[test]
fn buffer_tuner_allows_two_late_packets() {
    let mut tuner = HapticsBufferTuner::new(64);
    for _ in 0..3 {
        tuner.on_send(10_667);
    }
    assert_eq!(tuner.on_send(16_000), 40);
    assert_eq!(tuner.on_send(16_000), 40);
    assert_eq!(tuner.on_send(16_000), 54);
}

#[test]
fn mic_level_is_cubic() {
    let mut pcm = [0x00, 0x40, 0x00, 0xc0];
    assert_eq!(scale_mic_pcm(&mut pcm, 100, false), 500);
    scale_mic_pcm(&mut pcm, 50, false);
    assert_eq!(pcm, [0x00, 0x08, 0x00, 0xf8]);
}

/// Runs one second of `(speaker, haptics)` samples; which chunks have sound.
fn chunks_with_sound(
    extractor: &mut PcmAudioExtractor, signal: impl Fn(f64) -> (f64, f64),
) -> Vec<bool> {
    let sample = |value: f64| ((value * 32_767.0).clamp(-32_768.0, 32_767.0) as i16).to_le_bytes();
    let mut pcm = Vec::new();
    for frame in 0..48_000 {
        let (speaker, haptics) = signal(f64::from(frame) / 48_000.0);
        for value in [speaker, speaker, haptics, haptics] {
            pcm.extend(sample(value));
        }
    }
    let chunks = extractor.push_usb_audio(&pcm).unwrap();
    chunks.iter().map(|chunk| chunk.has_speaker_signal).collect()
}

fn tone(hz: f64, t: f64) -> f64 {
    (t * hz * std::f64::consts::TAU).sin()
}

#[test]
fn rumble_copied_to_the_speaker_stays_out_of_it() {
    let mut extractor = PcmAudioExtractor::new(PCM_WINDOW_FRAMES).unwrap();
    // Far over full scale, like the game's loudest rumble.
    let rumble = |t| 3.0 * tone(75.0, t);
    let copied = chunks_with_sound(&mut extractor, |t| (rumble(t), rumble(t)));
    assert!(copied.iter().all(|sound| !sound));
    // A low sound of its own is not a copy.
    let own = chunks_with_sound(&mut extractor, |t| (0.3 * tone(100.0, t), rumble(t)));
    assert!(own.iter().filter(|sound| **sound).count() >= own.len() - 1);
}

#[test]
fn music_on_all_channels_is_still_sound() {
    let mut extractor = PcmAudioExtractor::new(PCM_WINDOW_FRAMES).unwrap();
    let music = |t| 0.3 * tone(220.0, t) + 0.2 * tone(1760.0, t);
    let start = chunks_with_sound(&mut extractor, |t| (music(t), music(t)));
    assert!(start[8..].iter().all(|sound| *sound));
    // A bass passage keeps playing, until silence ends the stream.
    let bass = |t| 0.5 * tone(60.0, t);
    assert!(chunks_with_sound(&mut extractor, |t| (bass(t), bass(t))).iter().all(|sound| *sound));
    for _ in 0..3 {
        chunks_with_sound(&mut extractor, |_| (0.0, 0.0));
    }
    let rumble = chunks_with_sound(&mut extractor, |t| (bass(t), bass(t)));
    assert!(rumble[2..].iter().all(|sound| !sound));
}

#[test]
fn a_muted_speaker_has_no_sound() {
    let mut extractor = PcmAudioExtractor::new(PCM_WINDOW_FRAMES).unwrap();
    extractor.enhancer.set_volume_percent(0);
    let sound = chunks_with_sound(&mut extractor, |t| (0.3 * tone(440.0, t), 0.0));
    assert!(sound[20..].iter().all(|sound| !sound));
}
