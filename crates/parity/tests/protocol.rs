// SPDX-License-Identifier: AGPL-3.0-only
//! Random input through the C++ original and the Rust port; bytes must match.
use parity::*;
use vds_protocol::{audio::*, opus::MicAudioDecoder, pacing::*, packet::*, state::*, trigger::*, *};

#[test]
fn output_state_sequences() {
    for seed in 1..=400u64 {
        let mut rng = Rng(seed * 7919);
        let mut rust = DsOutputState::default();
        let mut saved = rust.host_state();
        let cpp = unsafe { cpp_state_new() };
        for step in 0..500 {
            let op = rng.below(12);
            let mut a = [0u8; 142];
            let mut b = [0u8; 142];
            unsafe {
                match op {
                    0..=3 => {
                        let mut report: [u8; 48] = rng.bytes();
                        report[0] = 2;
                        // Half the time realistic trigger opcodes and sparse flags.
                        if rng.flag() {
                            report[11] = [0x05, 0x21, 0x22, 0x25, 0x26][rng.below(5) as usize];
                            report[22] = [0x05, 0x21, 0x22, 0x25, 0x26][rng.below(5) as usize];
                            report[1] &= rng.byte();
                            report[2] &= rng.byte();
                        }
                        let slice = match rng.below(8) {
                            0 => &report[1..],
                            1 => &report[..rng.below(48) as usize],
                            _ => &report[..],
                        };
                        assert_eq!(rust.apply_usb_output_report(slice),
                                   cpp_state_apply(cpp, slice.as_ptr(), slice.len()));
                    }
                    4 => {
                        let (x, y) = (rng.flag(), rng.flag());
                        rust.set_audio_out_stream_active(x, y);
                        cpp_state_stream(cpp, x, y);
                    }
                    5 => {
                        let x = rng.flag();
                        rust.set_headset_mic_plugged(x);
                        cpp_state_headset(cpp, x);
                    }
                    6 => {
                        let x = rng.flag();
                        rust.set_mic_mute_led(x);
                        cpp_state_led(cpp, x);
                    }
                    7 => {
                        if rng.flag() {
                            saved = rust.host_state();
                            cpp_state_save(cpp);
                        } else {
                            rust.restore_host_state(saved.clone());
                            cpp_state_restore(cpp);
                        }
                    }
                    8 => {
                        let mut o: [u8; 37] = rng.bytes();
                        for i in [0, 1, 6, 7, 8, 9, 10] {
                            o[i] &= 1;
                        }
                        o[5] = if rng.flag() { 100 } else { rng.below(101) as u8 };
                        o[12] = rng.below(9) as u8;
                        o[13] = rng.below(4) as u8;
                        o[14] = rng.below(9) as u8;
                        let mut percent = || if rng.flag() { 100 } else { rng.below(501) as u16 };
                        let w = [percent(), percent(), percent()];
                        cpp_state_overrides(cpp, o.as_ptr(), w.as_ptr());
                        rust.set_companion_overrides(CompanionOverrides {
                            lightbar_override: o[0] == 1,
                            lightbar_enabled: o[1] == 1,
                            lightbar_color: [o[2], o[3], o[4]],
                            lightbar_brightness_percent: o[5],
                            player_led_enabled: o[6] == 1,
                            classic_rumble_v1: o[7] == 1,
                            right_trigger: (o[8] == 1).then(|| o[15..26].try_into().unwrap()),
                            left_trigger: (o[9] == 1).then(|| o[26..37].try_into().unwrap()),
                            test_rumble_power: (o[10] == 1).then_some(o[11]),
                            speaker_gain_level: o[12],
                            mic_processing: o[13],
                            mic_speaker_gain_level: o[14],
                            classic_rumble_gain_percent: w[0],
                            trigger_intensity_percent: w[1],
                            speaker_volume_percent: w[2],
                        });
                    }
                    9 => {
                        let (x, y) = (rng.flag(), rng.flag());
                        a[..78].copy_from_slice(&rust.build_bt_mic_state_report(x, y));
                        cpp_state_mic_state(cpp, x, y, b.as_mut_ptr());
                    }
                    10 => {
                        let (x, y) = (rng.flag(), rng.byte());
                        a = rust.build_bt_mic_report(x, y);
                        cpp_state_mic(cpp, x, y, b.as_mut_ptr());
                    }
                    _ => {
                        if rng.flag() {
                            a = rust.build_bt_init_report();
                            cpp_state_init(cpp, b.as_mut_ptr());
                        } else {
                            a[..78].copy_from_slice(&rust.build_bt_state_report());
                            cpp_state_report(cpp, b.as_mut_ptr());
                        }
                    }
                }
                assert_eq!(a, b, "report, seed {seed} step {step} op {op}");
                let mut state = [0u8; DS_STATE_SIZE];
                cpp_state_get(cpp, state.as_mut_ptr());
                assert_eq!(rust.state(), &state, "state, seed {seed} step {step} op {op}");
            }
        }
        unsafe { cpp_state_free(cpp) };
    }
}

#[test]
fn haptics_packets() {
    let mut rng = Rng(42);
    let mut rust = HapticsPacketBuilder::default();
    let cpp = unsafe { cpp_builder_new() };
    for _ in 0..20_000 {
        let haptics = rng.bytes::<64>().map(|b| b as i8);
        let speaker: SpeakerChunk = rng.bytes();
        let state: DsState = rng.bytes();
        let previous: DsState = rng.bytes();
        let (a, h) = (rng.flag(), rng.flag());
        unsafe {
            if rng.below(8) == 0 {
                let n = rng.byte();
                rust.set_buffer_length(n);
                cpp_builder_buffer(cpp, n);
            }
            if rng.flag() {
                let mut out = [0; BT_HAPTICS_REPORT_SIZE];
                cpp_builder_full(cpp, haptics.as_ptr(), speaker.as_ptr(), state.as_ptr(), a, h, out.as_mut_ptr());
                assert_eq!(rust.build_packet(&haptics, &speaker, &state, a, h), out);
            } else {
                let mut out = [0; BT_HAPTICS_ONLY_REPORT_SIZE];
                cpp_builder_only(cpp, haptics.as_ptr(), state.as_ptr(), a, h, out.as_mut_ptr());
                assert_eq!(rust.build_haptics_only_packet(&haptics, &state, a, h), out);
            }
            let mut out = [0; DS_STATE_SIZE];
            cpp_after_audio(previous.as_ptr(), state.as_ptr(), out.as_mut_ptr());
            assert_eq!(state_after_audio_packet(Some(&previous), &state), out);
        }
    }
    unsafe { cpp_builder_free(cpp) };
}

#[test]
fn trigger_effects() {
    let mut rng = Rng(99);
    for _ in 0..300_000 {
        let mut p: [u8; 17] = rng.bytes();
        p[0] = rng.below(9) as u8;
        for percent in [1, 2, 3, 5, 6].into_iter().chain(7..17) {
            p[percent] = rng.below(130) as u8;
        }
        if rng.flag() {
            p[4] = 0;
        }
        let mut rust = encode_companion_trigger_effect(&CompanionTriggerEffect {
            active: true, mode: p[0], target: 0, start_percent: p[1], wall_percent: p[2],
            force_percent: p[3], frequency_hz: p[4], end_percent: p[5], end_force_percent: p[6],
            zone_percents: p[7..17].try_into().unwrap(),
        });
        let mut cpp = [0; 11];
        unsafe { cpp_trigger_encode(p.as_ptr(), cpp.as_mut_ptr()) };
        assert_eq!(rust, cpp, "{p:?}");
        // Scale both the encoded effect and raw bytes a game might send.
        if rng.flag() {
            let raw: [u8; 11] = rng.bytes();
            rust[1..].copy_from_slice(&raw[1..]);
            cpp[1..].copy_from_slice(&raw[1..]);
        }
        let percent = rng.below(501) as u16;
        scale_trigger_effect(&mut rust, percent);
        unsafe { cpp_trigger_scale(cpp.as_mut_ptr(), percent) };
        assert_eq!(rust, cpp, "{p:?} at {percent}%");
    }
}

fn audio_stream(window: usize, seed: u64, pushes: usize) {
    let mut rng = Rng(seed);
    let mut rust = PcmAudioExtractor::new(window).unwrap();
    let cpp = unsafe { cpp_audio_new(window) };
    let mut frame = 0u64;
    let mut compared = 0;
    let mut out = vec![0u8; 267 * 64];
    let mut kind = 0;
    for push in 0..pushes {
        if push % 20 == 0 {
            kind = rng.below(4);
            let boost = [0.0, 1.0, 6.0, 12.0, 18.0, 30.0][rng.below(6) as usize];
            // Not 0: unlike vds, a muted speaker counts as no signal.
            let (volume, gain, mono) = (1 + rng.below(110) as u16, rng.below(1100) as u16, rng.flag());
            rust.enhancer.set_boost_db(boost);
            rust.enhancer.set_volume_percent(volume);
            rust.haptics.set_gain_percent(gain);
            rust.set_speaker_mono(mono).unwrap();
            unsafe { cpp_audio_set(cpp, boost, volume, gain, mono) };
        }
        let frames = 1 + rng.below(600);
        let mut pcm = Vec::new();
        for _ in 0..frames {
            let t = frame as f64 / 48_000.0;
            frame += 1;
            for channel in 0..4 {
                let sample = match kind {
                    0 => 0,
                    1 => rng.draw() as i16,
                    2 => ((t * 440.0 * (channel + 1) as f64 * std::f64::consts::TAU).sin() * 32_000.0) as i16,
                    _ if channel > 1 => ((t * 160.0 * std::f64::consts::TAU).sin() * 20_000.0) as i16,
                    _ => 0,
                };
                pcm.extend(sample.to_le_bytes());
            }
        }
        // Split at odd byte positions too.
        let cut = rng.below(pcm.len() as u64 + 1) as usize;
        for part in [&pcm[..cut], &pcm[cut..]] {
            let count = unsafe { cpp_audio_push(cpp, part.as_ptr(), part.len(), out.as_mut_ptr(), 64) };
            let chunks = rust.push_usb_audio(part).unwrap();
            assert_eq!(chunks.len(), count);
            for (chunk, bytes) in chunks.iter().zip(out.as_chunks::<267>().0) {
                compared += 1;
                let haptics = chunk.haptics.map(|s| s as u8);
                assert_eq!(haptics[..], bytes[..64], "haptics, window {window} chunk {compared}");
                assert_eq!(chunk.speaker[..], bytes[64..264], "speaker, window {window} chunk {compared}");
                assert_eq!([chunk.has_signal(), chunk.has_haptics_signal, chunk.has_speaker_signal],
                           [bytes[264] != 0, bytes[265] != 0, bytes[266] != 0]);
            }
        }
        let (mut sum, mut count, mut max) = (0.0, 0, 0.0);
        unsafe { cpp_audio_stats(cpp, &mut sum, &mut count, &mut max) };
        assert_eq!(rust.enhancer.take_limiter_stats(),
                   SpeakerLimiterStats { reduction_db_sum: sum, frames: count, max_reduction_db: max });
    }
    assert!(compared > pushes / 4, "only {compared} chunks compared");
    unsafe { cpp_audio_free(cpp) };
}

#[test]
fn audio_window_512() {
    audio_stream(512, 5, 1500);
}

#[test]
fn audio_window_480() {
    audio_stream(480, 6, 800);
}

#[test]
fn audio_other_windows() {
    audio_stream(256, 7, 300);
    audio_stream(32, 8, 40);
}

#[test]
fn mic_audio() {
    let mut rng = Rng(11);
    let mut rust = MicAudioDecoder::new().unwrap();
    let cpp = unsafe { cpp_mic_new() };
    let mut decoded = 0;
    for _ in 0..3000 {
        let mut payload: [u8; MIC_OPUS_SIZE] = rng.bytes();
        // A mono 10 ms CELT header usually, so most packets decode.
        if rng.below(10) != 0 {
            payload[0] = 0xf0;
        }
        let mut out = vec![0u8; 480 * 4];
        let size = unsafe { cpp_mic_decode(cpp, payload.as_ptr(), out.as_mut_ptr()) };
        match rust.decode(&payload) {
            Ok(mut pcm) => {
                assert_eq!(pcm, out[..size as usize]);
                let (volume, muted) = (rng.below(130) as u16, rng.below(5) == 0);
                let peak = unsafe { cpp_mic_scale(out.as_mut_ptr(), pcm.len(), volume, muted) };
                assert_eq!(scale_mic_pcm(&mut pcm, volume, muted), peak);
                assert_eq!(pcm, out[..pcm.len()]);
                decoded += 1;
            }
            Err(_) => assert_eq!(size, -1),
        }
    }
    assert!(decoded > 2000, "only {decoded} decoded");
    unsafe { cpp_mic_free(cpp) };
}

#[test]
fn pacing() {
    let mut rng = Rng(13);
    unsafe {
        for initial in [0, 40, 64, 128, 255] {
            let mut rust = HapticsBufferTuner::new(initial);
            let cpp = cpp_tuner_new(initial);
            for _ in 0..20_000 {
                let gap = if rng.below(60) == 0 { rng.below(300_000) } else { 9_000 + rng.below(4_000) } as i64;
                assert_eq!(rust.on_send(gap), cpp_tuner_send(cpp, gap));
            }
            cpp_tuner_free(cpp);
        }
        let mut rust = AudioQueueTrimmer::default();
        let cpp = cpp_trim_new();
        for _ in 0..50_000 {
            let depth = if rng.below(200) == 0 { 1 } else { 3 + rng.below(4) } as usize;
            assert_eq!(rust.should_trim(depth, 2), cpp_trim(cpp, depth, 2));
        }
        cpp_trim_free(cpp);
    }
}

#[test]
fn packet_parsing() {
    let mut rng = Rng(17);
    for _ in 0..100_000 {
        let mut packet: [u8; 90] = rng.bytes();
        if rng.below(10) != 0 {
            packet[0] = 0xa1;
            packet[1] = 0x31;
        }
        let packet = &packet[..rng.below(91) as usize];
        let (p, n) = (packet.as_ptr(), packet.len());
        let mut out = [0u8; 91];
        unsafe {
            assert_eq!(bt_input_payload_type(packet) as i32, cpp_payload_type(p, n));
            let input = bt_input_to_usb_input(packet);
            assert_eq!(input.is_some(), cpp_input(p, n, out.as_mut_ptr()));
            if let Some(input) = input {
                assert_eq!(input[..], out[..64]);
            }
            let size = cpp_feature_set(p, n, out.as_mut_ptr());
            assert_eq!(feature_set_packet(packet), out[..size]);
        }
    }
}
