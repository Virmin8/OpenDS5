// SPDX-License-Identifier: AGPL-3.0-only
//! Personas, companion commands, chords and control requests against the C++.
//! The clock is global, so tests that use it run in one #[test].
use parity::*;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vds_core::companion::{AudioStatus, Runtime};
use vds_core::config::ControllerTarget;
use vds_core::control::*;
use vds_core::input::*;
use vds_core::log::NoLog;
use vds_protocol::persona::*;
use vds_protocol::trigger::CompanionTriggerEffect;

const BASE_NS: i64 = 1_000_000_000_000;

struct Pair {
    cpp: Ptr,
    rust: Runtime,
    input: InputState,
    base: Instant,
    ns: i64,
    dir: PathBuf,
    trace: u32,
    reload: bool,
}

impl Pair {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("vds-parity-{}-{name}", std::process::id()));
        for side in ["cpp", "rust"] {
            std::fs::create_dir_all(dir.join(side)).unwrap();
        }
        let path = |file: &str| CString::new(dir.join("cpp").join(file).to_str().unwrap()).unwrap();
        let base = Instant::now();
        let cpp = unsafe {
            cpp_set_time(BASE_NS);
            cpp_core_new(path("db").as_ptr(), path("log").as_ptr())
        };
        Self { cpp, rust: Runtime::new(base), input: InputState::default(), base, ns: 0, dir, trace: 0, reload: false }
    }

    fn advance(&mut self, ms: u64) {
        self.ns += ms as i64 * 1_000_000;
        unsafe { cpp_set_time(BASE_NS + self.ns) };
    }

    fn now(&self) -> Instant {
        self.base + Duration::from_nanos(self.ns as u64)
    }

    fn request(&mut self, request: &str, status: [u8; 4], ports: u32) -> (String, String) {
        let mut out = vec![0; 1 << 20];
        let size = unsafe {
            cpp_core_request(self.cpp, request.as_ptr(), request.len(), status.as_ptr(), ports, out.as_mut_ptr(), out.len())
        };
        out.truncate(size);
        let controllers = [
            ControllerStatus { address: "aa:bb:cc:dd:ee:01".into(), ..Default::default() },
            ControllerStatus {
                address: "aa:bb:cc:dd:ee:02".into(),
                connected: status[0] != 0,
                path: "/dev/vds1".into(),
                battery_status: (status[1] != 0xff).then_some(status[1]),
                rssi: (status[2] != 0).then_some(status[3] as i8),
            },
        ];
        let ports: Vec<_> = (0..ports)
            .map(|port| PortStatus { port, path: format!("/dev/vds{port}"), ..Default::default() })
            .collect();
        let target = |n: u8, name: &str, online| ControllerTarget {
            address: format!("aa:bb:cc:dd:ee:0{n}"), name: name.into(), online, ..Default::default()
        };
        let now = self.now();
        let rust = match parse_command(request) {
            // The C++ and Rust logs share one file, so their tails must match.
            Some((name, fields)) if name == "log" => {
                handle_log_request(&fields, &self.dir.join("cpp/log.copy"), &mut self.trace, &NoLog)
            }
            _ => Control {
                db_path: &self.dir.join("rust/db"),
                controllers: &controllers,
                ports: &ports,
                list_targets: &|| Ok(vec![target(3, "Pad \"3\"", true), target(1, "Pad\t1", false), target(2, "Pad é2", true)]),
                trace_flags: &mut self.trace,
                reload_requested: &mut self.reload,
                companion: &mut self.rust,
                logger: &NoLog,
                now,
            }
            .handle(request),
        };
        (String::from_utf8(out).unwrap(), rust)
    }

    fn check(&mut self, request: &str, status: [u8; 4], ports: u32) -> String {
        let (cpp, rust) = self.request(request, status, ports);
        assert_eq!(cpp, rust, "request {request}");
        assert_eq!(self.dump_cpp(), self.dump_rust(), "state after {request}");
        assert_eq!(unsafe { cpp_core_take_reload(self.cpp) }, std::mem::take(&mut self.reload), "{request}");
        rust
    }

    fn dump_cpp(&self) -> String {
        let mut out = vec![0; 4096];
        let size = unsafe { cpp_core_dump(self.cpp, out.as_mut_ptr(), out.len()) };
        out.truncate(size);
        String::from_utf8(out).unwrap()
    }

    fn dump_rust(&self) -> String {
        let (s, a) = (&self.rust.settings, &self.rust.actuation);
        let effect = |e: &CompanionTriggerEffect| {
            if !e.active {
                return "- ".to_string();
            }
            [e.mode, e.target, e.start_percent, e.wall_percent, e.force_percent, e.frequency_hz, e.end_percent, e.end_force_percent]
                .iter().chain(&e.zone_percents).map(|v| format!("{v} ")).collect()
        };
        let b = |v: bool| u64::from(v);
        let settings = [
            s.haptics_gain_percent.into(), s.classic_rumble_gain_percent.into(), b(s.classic_rumble_v1),
            s.haptics_buffer_length.into(), b(s.haptics_buffer_auto), s.trigger_effect_intensity_percent.into(),
            b(s.player_led_enabled), b(s.led_enabled), b(s.idle_disconnect_enabled), s.idle_disconnect_timeout_minutes.into(),
            s.speaker_volume_percent.into(), s.speaker_gain_level.into(), s.speaker_boost_db.into(),
            s.lightbar_color[0].into(), s.lightbar_color[1].into(), s.lightbar_color[2].into(), s.lightbar_brightness_percent.into(),
            b(s.lightbar_override_enabled), b(s.mic_muted), b(s.duplex_enabled), s.mic_volume_percent.into(),
            b(s.mute_led_enabled), s.mic_processing.into(), s.mic_speaker_gain_level.into(), s.mute_button_mode.into(),
            s.mute_keyboard_usage.into(), s.mute_keyboard_modifiers.into(), b(s.usb_suspend_disconnect_enabled),
            b(s.sleep_keybind_enabled), b(s.speaker_volume_shortcut_enabled), b(s.profile_shortcut_enabled),
            s.host_persona as u64, b(s.touchpad_pointer_enabled), a.version,
        ];
        let test = a.test_trigger.map(|(e, _)| e).unwrap_or_default();
        let (rumble, power) = a.test_rumble.map_or((0, 0), |(power, _)| (1, power));
        format!(
            "{}{}{}{}{rumble} {power} {} {} ",
            settings.map(|v| format!("{v} ")).concat(), effect(&a.persistent_left), effect(&a.persistent_right),
            effect(&test), b(a.power_off_pending), self.trace
        )
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        unsafe { cpp_core_free(self.cpp) };
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const COMMANDS: [u8; 42] = [
    0x01, 0x02, 0x03, 0x04, 0x05, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x19,
    0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x32, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46,
    0x30, 0xff,
];

fn command_request(rng: &mut Rng) -> String {
    let mut report = [0u8; 64];
    report[..7].copy_from_slice(&[2, b'D', b'S', b'5', b'B', 1, 16]);
    report[7] = rng.pick(&COMMANDS);
    report[8] = rng.byte();
    let value = match rng.below(4) {
        0 => rng.below(3),
        1 => rng.below(130),
        2 => rng.below(7) | rng.below(4) << 8,
        _ => rng.draw() & 0xffff,
    } as u16;
    report[9..11].copy_from_slice(&value.to_le_bytes());
    let limit = rng.pick(&[21, 101, 103, 256]);
    for byte in &mut report[11..] {
        *byte = rng.below(limit) as u8;
    }
    if report[7] == 0x23 {
        for slot in 0..rng.below(17) as usize {
            report[11 + slot * 3..][..3]
                .copy_from_slice(&[0x20 + slot as u8, 1 + rng.below(4) as u8, rng.below(21) as u8]);
        }
    }
    if report[7] == 0x1e && rng.flag() {
        for i in 0..21 {
            report[11 + i] = i as u8;
        }
    }
    if rng.below(30) == 0 {
        let at = rng.below(11) as usize;
        report[at] = rng.byte();
    }
    let report: Vec<_> = report.iter().map(u8::to_string).collect();
    format!(r#"{{"command":"companion","op":"{}","report":[{}]}}"#, rng.pick(&["set", "write"]), report.join(","))
}

fn companion_and_input() {
    let mut rng = Rng(21);
    for round in 0..150 {
        let mut pair = Pair::new("companion");
        for _ in 0..120 {
            // Mostly connected, so commands act.
            let status = [u8::from(rng.below(6) != 0), rng.pick(&[0xff, 0x05, 0x1a, 0x2f]), rng.below(2) as u8, rng.byte()];
            let words: [u32; 6] = std::array::from_fn(|_| rng.draw() as u32);
            let halves: [u16; 3] = std::array::from_fn(|_| rng.draw() as u16);
            let flags = rng.byte() & 31;
            unsafe { cpp_core_audio_status(pair.cpp, flags, words.as_ptr(), halves.as_ptr()) };
            let bit = |i: u8| flags & (1 << i) != 0;
            pair.rust.audio_status = AudioStatus {
                controller_ready: bit(0), duplex_active: bit(1), mic_streaming: bit(2), headset_plugged: bit(3), headset_route: bit(4),
                mic_packets_received: words[0], mic_packets_dropped: words[1], mic_decode_success: words[2],
                mic_decode_fail: words[3], mic_write_success: words[4], mic_write_short: words[5],
                mic_last_decoded_samples: halves[0], mic_last_written_bytes: halves[1], mic_peak_permille: halves[2],
            };
            let request = command_request(&mut rng);
            pair.check(&request, status, 4);
            for id in [1, 3, 4, 8] {
                pair.check(&format!(r#"{{"command":"companion","op":"get","report_id":[{id}]}}"#), status, 4);
            }
            assert_eq!(unsafe { cpp_core_deadline(pair.cpp) },
                pair.rust.next_actuation_deadline().map_or(-1, |at| BASE_NS + (at - pair.base).as_nanos() as i64));

            // Held and changing buttons, biased towards modifiers and chords.
            let mut report = [0u8; 64];
            for _ in 0..rng.below(60) {
                match rng.below(5) {
                    0 => report = rng.bytes(),
                    1 => {
                        report[10] = rng.pick(&[0, 1, 2, 4, 0x10, 0x20, 0x12]);
                        report[8] = rng.below(9) as u8 | rng.pick(&[0, 0, 0x80, 0x20]);
                        report[9] = rng.pick(&[0, 0, 1, 2, 4, 8]);
                    }
                    2 => report[8] = (report[8] & 0xf0) | rng.below(9) as u8,
                    _ => {}
                }
                pair.advance(rng.pick(&[1, 4, 4, 4, 30, 90, 200]));
                let size = if rng.below(50) == 0 { rng.below(64) as usize } else { 64 };
                let (mut cpp, mut rust) = (report, report);
                unsafe { cpp_core_translate(pair.cpp, cpp.as_mut_ptr(), size) };
                let now = pair.now();
                pair.input.translate(&mut pair.rust, &mut rust[..size], now);
                assert_eq!(cpp, rust, "round {round}, input {report:?}, {:?}", pair.input);
                assert_eq!(unsafe { cpp_input_active(report.as_ptr(), size) }, controller_input_active(&report[..size]));
                assert_eq!(unsafe { cpp_core_expire(pair.cpp) }, pair.rust.expire_actuation(now));
            }
        }
    }
}

fn control_requests() {
    const ADDRESSES: [&str; 6] = [
        "aa:bb:cc:dd:ee:01", "AA:BB:CC:DD:EE:02", "aa:bb:cc:dd:ee:03", "aa:bb:cc:dd:ee:09", "aa-bb-cc-dd-ee-01", "",
    ];
    let mut rng = Rng(77);
    let mut pair = Pair::new("control");
    let db = |pair: &Pair, side: &str| std::fs::read(pair.dir.join(side).join("db")).unwrap_or_default();
    let (mut attached, mut failed) = (0, 0);
    for _ in 0..6000 {
        let address = rng.pick(&ADDRESSES);
        let ports = rng.pick(&["", "0", "1,2", "3", "2,2", "4", "3,0", "99999999999", "x"]);
        let profile = rng.pick(&["", "ds5", "dse", "ds4"]);
        let mut request = match rng.below(12) {
            0..=3 => format!(r#"{{"command":"attach","address":"{address}","profile":"{profile}","ports":[{ports}]}}"#),
            4 | 5 => format!(r#"{{"command":"detach","address":"{address}"}}"#),
            6 => r#"{"command":"list"}"#.into(),
            7 => r#" { "command" : "list-targets" } "#.into(),
            8 => format!(r#"{{"command":"trace","mode":"{}","scope":"{}"}}"#, rng.pick(&["on", "off", "x"]),
                rng.pick(&["all", "input", "output", "input-audio", "input-control,output", "output,input-audio", "no", ""])),
            9 => r#"{"command":"nope \u0041\n\"é"}"#.into(),
            10 => r#"{"command":"companion","op":"get","report_id":[1]}"#.into(),
            _ => r#"{"command":["1"]}"#.into(),
        };
        // Sometimes damage it: drop, duplicate or replace one character.
        if rng.below(3) == 0 {
            let mut chars: Vec<char> = request.chars().collect();
            let at = rng.below(chars.len() as u64) as usize;
            match rng.below(3) {
                0 => drop(chars.remove(at)),
                1 => chars.insert(at, chars[at]),
                _ => chars[at] = rng.pick(&['"', '\\', '{', '}', '[', ']', ',', ':', ' ', '\n', '0', 'z', '\u{1}']),
            }
            request = chars.into_iter().collect();
        }
        let status = [rng.below(2) as u8, 0x15, 1, 0xf0];
        let reply = pair.check(&request, status, rng.pick(&[0, 1, 4, 4, 4]));
        attached += usize::from(reply.starts_with(r#"{"OK":true,"error":"","address""#));
        failed += usize::from(reply.starts_with(r#"{"OK":false"#));
        assert_eq!(db(&pair, "cpp"), db(&pair, "rust"), "database after {request}");
    }
    assert!(attached > 100 && failed > 100, "{attached} changes, {failed} errors");
}

fn log_requests() {
    let pair = &mut Pair::new("log");
    let copy = pair.dir.join("cpp/log.copy");
    let log = pair.dir.join("cpp/log");
    for text in [String::new(), "one\ntwo\r\nthree".into(), (0..9000).map(|i| format!("line {i} \"quoted\" and padding\n")).collect()] {
        for options in ["", r#","lines":"3""#, r#","lines":"99999""#, r#","lines":"0""#, r#","lines":"x""#, r#","lines":"123456""#,
            r#","trace":"on""#, r#","trace":"off","scope":"all""#, r#","trace":"on","scope":"bad""#, r#","trace":"up""#, r#","other":"1""#] {
            std::fs::write(&log, &text).unwrap();
            // The C++ logger appends its own trace line before reading, so
            // compare against what is in the file afterwards.
            let request = format!(r#"{{"command":"log"{options}}}"#);
            let mut out = vec![0; 1 << 20];
            let size = unsafe { cpp_core_request(pair.cpp, request.as_ptr(), request.len(), [0; 4].as_ptr(), 0, out.as_mut_ptr(), out.len()) };
            std::fs::copy(&log, &copy).unwrap();
            let (_, fields) = parse_command(&request).unwrap();
            let rust = handle_log_request(&fields, Path::new(&copy), &mut pair.trace, &NoLog);
            assert_eq!(std::str::from_utf8(&out[..size]).unwrap(), rust, "{request}");
        }
    }
}

#[test]
fn daemon_core() {
    companion_and_input();
    control_requests();
    log_requests();
}

#[test]
fn personas() {
    let mut rng = Rng(31);
    let mut rust = PersonaState::default();
    let cpp = unsafe { cpp_persona_new() };
    for _ in 0..200_000 {
        let value = rng.below(3) as u8;
        let persona = HostPersona::from_value(value).unwrap();
        let mut report: [u8; 64] = rng.bytes();
        let size = if rng.below(20) == 0 { rng.below(65) as usize } else { 64 };
        let mut out = [0u8; 64];
        let written = unsafe { cpp_persona_input(cpp, value, report.as_ptr(), size, out.as_mut_ptr()) };
        assert_eq!(persona_input_report(persona, &report[..size], &mut rust).unwrap_or_default(), out[..written]);

        report[..2].copy_from_slice(&rng.pick(&[[5, 1], [5, 2], [5, 3], [0, 8], [1, 3], [9, 9]]));
        if report[0] == 1 {
            report[2] = rng.below(12) as u8;
        }
        let size = rng.below(12) as usize;
        let some = unsafe { cpp_persona_output(cpp, value, report.as_ptr(), size, out.as_mut_ptr()) };
        assert_eq!(persona_output_to_ds5(persona, &report[..size], &mut rust), some.then(|| *out.first_chunk().unwrap()));

        let id = rng.pick(&[0x02, 0x12, 0xa3, 0x81, 0x00]);
        let (mut calibration, mut pairing): ([u8; 41], [u8; 20]) = (rng.bytes(), rng.bytes());
        calibration[0] = rng.pick(&[5, 5, 0]);
        pairing[0] = rng.pick(&[9, 9, 0]);
        let (c, p) = (&calibration[..rng.pick(&[41, 35, 34, 0])], &pairing[..rng.pick(&[20, 7, 6, 0])]);
        let want = rng.below(80) as usize;
        let written = unsafe { cpp_ds4_feature(id, want, c.as_ptr(), c.len(), p.as_ptr(), p.len(), out.as_mut_ptr()) };
        assert_eq!(ds4_feature_report(id, want, c, p), out[..written]);
    }
    unsafe { cpp_persona_free(cpp) };
}
