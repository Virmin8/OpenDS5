// SPDX-License-Identifier: AGPL-3.0-only
//! The bridge against the C++: same frames, input, settings and link
//! behaviour in; same packets, frames, stats and log lines out.
use parity::*;
use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::time::{Duration, Instant};
use vds_core::Result;
use vds_core::bridge::*;
use vds_core::companion::Runtime;
use vds_core::control::parse_command;
use vds_core::log::{FileLogger, NoLog};
use vds_protocol::frame::FrameType;
use vds_protocol::persona::HostPersona;

const BASE_NS: i64 = 1_000_000_000_000;

/// The simulated link; mirrors `Io` in shim_bridge.cc.
struct Io<'a> {
    seed: Cell<u64>,
    busy: u32,
    slow: u32,
    ns: &'a Cell<i64>,
    events: RefCell<Vec<u8>>,
}

impl Io<'_> {
    fn roll(&self) -> u32 {
        self.seed.set(self.seed.get().wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
        ((self.seed.get() >> 33) % 100) as u32
    }
    fn event(&self, tag: u8, bytes: &[u8]) {
        let mut events = self.events.borrow_mut();
        events.push(tag);
        events.extend((bytes.len() as u16).to_le_bytes());
        events.extend(bytes);
    }
    fn attempt(&self) -> bool {
        if self.roll() < self.slow {
            self.ns.set(self.ns.get() + i64::from(self.roll()) * 333_000);
        }
        self.roll() >= self.busy
    }
}

impl Bluetooth for &Io<'_> {
    fn try_send(&mut self, report: &[u8]) -> Result<bool> {
        let sent = self.attempt();
        self.event(if sent { 1 } else { 2 }, report);
        Ok(sent)
    }
    fn get_feature(&mut self, id: u8) -> Result<Option<Vec<u8>>> {
        self.event(3, &[id]);
        if self.roll() < 50 {
            return Ok(None);
        }
        let size = 1 + self.roll() % 63;
        let mut reply: Vec<u8> = (0..size).map(|_| self.roll() as u8).collect();
        if self.roll() < 90 {
            reply[0] = id;
        }
        Ok(Some(reply))
    }
    fn set_feature(&mut self, report: &[u8]) -> Result<()> {
        self.event(4, report);
        Ok(())
    }
}

impl Usb for &Io<'_> {
    fn write_frame(&mut self, kind: FrameType, payload: &[u8]) -> Result<bool> {
        let sent = self.attempt();
        self.event(16 + kind as u8 * 2 + u8::from(!sent), payload);
        Ok(sent)
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Usb(FrameType),
    Input,
    Flush,
    Waveout,
    RetryMic,
    FlushState,
    Apply,
    FeatureReply,
    Store,
    Cache(bool),
    Reset,
    Disconnect,
    Persona(HostPersona),
    Prime(usize),
    Stats,
    Status,
    Settings,
}

/// `steady` sessions are mostly uninterrupted audio, as in a game.
fn usb_frame(rng: &mut Rng, phase: &mut u32, loud: u64, steady: bool) -> (FrameType, Vec<u8>) {
    match if steady && rng.below(60) != 0 { 9 } else { rng.below(20) } {
        0 => (FrameType::UsbInterface, if rng.below(20) == 0 { rng.bytes::<3>().to_vec() } else {
            vec![rng.below(4) as u8, rng.below(3) as u8, rng.pick(&[0, 1, 1, 2, 2, 3]), 0]
        }),
        1 | 2 => {
            let mut report: [u8; 48] = rng.bytes();
            report[0] = rng.pick(&[2, 2, 2, 2, 5, 0, 1]);
            if rng.flag() {
                report[1..].fill(rng.pick(&[0, 1, 2]));
            }
            if report[0] != 2 {
                let head = rng.pick(&[[8, 0], [3, 4], [1, 0], [2, 0]]);
                report[1..3].copy_from_slice(&head);
            }
            let size = rng.pick(&[48, 48, 48, 33, 32, 5, 4, 1, 0]);
            (FrameType::UsbHidOut, report[..size].to_vec())
        }
        3 => (FrameType::UsbFeatureGet,
            [rng.pick(&[0x05, 0x09, 0x20, 0x81, 0x02, 0x12, 0xa3]), rng.pick(&[0, 41, 64]), rng.pick(&[0, 0, 1])]
                [..rng.pick(&[3, 3, 3, 2, 1, 0])].to_vec()),
        4 => {
            let mut report: [u8; 64] = rng.bytes();
            report[0] = rng.pick(&[0x80, 0x80, 0x80, 0x08]);
            let repeat = usize::from(rng.below(3) == 0);
            if repeat == 1 {
                report[1] = 0x80;
            }
            report[1 + repeat] = rng.pick(&[6, 6, 6, 1]);
            report[2 + repeat] = rng.pick(&[2, 2, 4, 4, 9]);
            report[3 + repeat] = if steady { 0 } else { rng.below(2) as u8 };
            report[5 + repeat] = rng.pick(&[8, 8, 4]);
            (FrameType::UsbFeatureSet, report[..rng.pick(&[64, 64, 64, 64, 5, 4, 3, 2, 1, 0])].to_vec())
        }
        5 if rng.below(10) == 0 => (rng.pick(&[FrameType::Status, FrameType::UsbHidIn]), vec![1, 2]),
        _ => {
            // A few milliseconds of 4-channel audio: tone, noise or silence.
            let frames = rng.pick(if steady { &[240, 480, 480] } else { &[48, 96, 96, 240, 480] });
            let mut pcm = Vec::with_capacity(frames * 8 + 3);
            for _ in 0..frames {
                *phase += 1;
                let tone = (f64::from(*phase) * 0.05).sin() * 20000.0;
                for channel in 0..4 {
                    let sample = match loud {
                        0 => 0,
                        1 if channel >= 2 => tone as i16,
                        1 => 0,
                        // The haptics are not an exact copy, which vdsd would keep
                        // out of the speaker.
                        2 => tone as i16 + i16::from(channel >= 2),
                        _ => rng.draw() as i16,
                    };
                    pcm.extend(sample.to_le_bytes());
                }
            }
            if !steady && rng.below(40) == 0 {
                pcm.extend([1, 2, 3]);
            }
            (FrameType::UsbAudioOut, pcm)
        }
    }
}

fn bt_input(rng: &mut Rng, held: &mut [u8; 63]) -> Vec<u8> {
    let mut packet = [0u8; 79];
    packet[..3].copy_from_slice(&[0xa1, 0x31, 0x01]);
    match rng.below(10) {
        0 | 1 => {
            // Mic audio: 10 ms mono CELT, or damaged.
            packet[2] = 0x02;
            for byte in &mut packet[3..] {
                *byte = rng.byte();
            }
            if rng.below(12) != 0 {
                packet[4] = 0xf0;
                packet[3] = 0xf0;
            }
            return packet[..if rng.below(40) == 0 { rng.below(79) as usize } else { 79 }].to_vec();
        }
        2 if rng.below(8) == 0 => {
            packet[2] = rng.byte();
            packet[1] = rng.pick(&[0x31, 0x01]);
            return packet[..rng.below(79) as usize].to_vec();
        }
        3 | 4 => {
            held[7] = rng.pick(&[8, 8, 8, 0x28, 2]);
            held[8] = rng.pick(&[0, 0, 1, 0x20]);
            held[9] = rng.pick(&[0, 0, 0, 4, 4, 1, 2]);
            held[52] = rng.pick(&[0x0a, 0x15, 0xff]);
            if rng.below(4) == 0 {
                held[53] = rng.below(4) as u8;
            }
            if rng.below(6) == 0 {
                held[..6].copy_from_slice(&rng.bytes::<6>());
            } else {
                held[..6].copy_from_slice(&[128, 128, 128, 128, 0, 0]);
            }
        }
        _ => {}
    }
    packet[3..66].copy_from_slice(held);
    packet.to_vec()
}

fn companion_request(rng: &mut Rng) -> String {
    // SET commands that matter to the bridge, with plausible values.
    let (id, value, payload): (u8, u16, [u8; 11]) = match rng.below(24) {
        0 => (0x01, rng.pick(&[0, 50, 100, 250, 1000]), [0; 11]),
        1 | 2 => (0x03, rng.below(4).min(1) as u16, [0; 11]),
        3 => (0x04, 0, [0; 11]),
        // Not 0: unlike vds, a muted speaker gets haptics-only packets.
        4 => (0x07, 1 + rng.below(100) as u16, [0; 11]),
        5 => (0x08, rng.below(101) as u16, rng.bytes()),
        6 => (0x09, rng.below(2) as u16, [0; 11]),
        7 => (0x0a, rng.below(4) as u16, [0; 11]),
        8 | 9 => (0x0b, rng.pick(&[0, 0, 40, 64, 128]), [0; 11]),
        10 => (0x0c, rng.below(101) as u16, [0; 11]),
        11 => (0x0d, rng.below(3) as u16 | (rng.below(3) as u16) << 8, [0; 11]),
        12 => (0x0e, 0, [0; 11]),
        13..=15 => (0x19, rng.below(4).min(1) as u16, [0; 11]),
        16 => (0x1a, rng.below(101) as u16, [0; 11]),
        17 => (0x1b, rng.below(3) as u16 / 2, [0; 11]),
        18 => (0x1c, rng.below(3) as u16 + 1, [0; 11]),
        19 => (0x41, rng.below(7) as u16 | (rng.below(3) as u16) << 8, std::array::from_fn(|i| (i * 9) as u8 + 1)),
        20 => (0x43, rng.below(2) as u16, [0; 11]),
        21 => (0x46, rng.below(18) as u16 + 1, [0; 11]),
        22 => (rng.pick(&[0x44, 0x45, 0x25, 0x24]), rng.below(2) as u16, [0; 11]),
        _ => (rng.pick(&[0x05, 0x13, 0x32]), rng.below(7) as u16 + 1, [0; 11]),
    };
    let mut report = [0u8; 64];
    report[..7].copy_from_slice(&[2, b'D', b'S', b'5', b'B', 1, 16]);
    report[7] = id;
    report[9..11].copy_from_slice(&value.to_le_bytes());
    report[11..22].copy_from_slice(&payload);
    let report: Vec<_> = report.iter().map(u8::to_string).collect();
    format!(r#"{{"command":"companion","op":"set","report":[{}]}}"#, report.join(","))
}

/// The log without timestamps, whose format is checked separately.
fn log_lines(path: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .map(|line| {
            let (time, rest) = line.split_once('|').unwrap();
            assert!(time.len() == 29 && time.as_bytes()[10] == b'T' && time.as_bytes()[19] == b'.', "{time}");
            rest.to_string()
        })
        .collect()
}

#[derive(Default)]
struct Seen {
    log: std::collections::BTreeSet<String>,
    full: u64,
    haptics_only: u64,
    mic_frames: u64,
}

fn session(seed: u64, steps: u32, seen: &mut Seen) {
    let mut rng = Rng(seed * 7919 + 1);
    let dir = std::env::temp_dir().join(format!("vds-bridge-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (cpp_log, rust_log) = (dir.join("cpp.log"), dir.join("rust.log"));
    let db = dir.join("db");
    let c_path = |path: &std::path::Path| CString::new(path.to_str().unwrap()).unwrap();
    let (busy, slow) = (rng.pick(&[0, 0, 5, 40]), rng.pick(&[0, 3, 20]));
    let trace = rng.pick(&[0, 7, 7, 1, 2, 4]);
    let steady = seed.is_multiple_of(2);

    let base = Instant::now();
    let ns = Cell::new(0i64);
    let clock = || base + Duration::from_nanos(ns.get() as u64);
    let (core, cpp) = unsafe {
        cpp_set_time(BASE_NS);
        let core = cpp_core_new(c_path(&db).as_ptr(), c_path(&cpp_log).as_ptr());
        cpp_core_trace(core, trace);
        (core, cpp_bridge_new(core, seed, busy, slow))
    };
    let io = Io { seed: Cell::new(seed), busy, slow, ns: &ns, events: Default::default() };
    let logger = FileLogger::open(&rust_log).unwrap();
    let mut settings = BridgeSettings { mic_forced: rng.below(6) == 0, ..Default::default() };
    unsafe { cpp_bridge_mic_forced(settings.mic_forced) };
    let mut companion = Runtime::new(base);
    let mut port = Port::new("/dev/vds0").unwrap();
    let (mut phase, mut held, mut loud, mut stalled) = (0, [0u8; 63], 2, false);
    let mut out = vec![0u8; 1 << 20];
    held[7] = 8;

    let mut run = |op: Op, data: &[u8], connected: bool, companion: &mut Runtime, port: &mut Port| {
        let (code, arg) = match op {
            Op::Usb(kind) => (0, kind as u32),
            Op::Input => (1, 0),
            Op::Flush => (2, 0),
            Op::Waveout => (3, 0),
            Op::RetryMic => (4, 0),
            Op::FlushState => (5, 0),
            Op::Apply => (6, 0),
            Op::FeatureReply => (7, 0),
            Op::Store => (8, 0),
            Op::Cache(trace) => (9, trace.into()),
            Op::Reset => (10, 0),
            Op::Disconnect => (11, 0),
            Op::Persona(persona) => (12, persona as u32),
            Op::Prime(chunks) => (13, chunks as u32),
            Op::Stats => (14, 0),
            Op::Status => (15, 0),
            Op::Settings => (16, 0),
        };
        let expected = unsafe { cpp_bridge_call(cpp, code, arg, data.as_ptr(), data.len(), connected) };
        let (mut bt, mut usb) = (&io, &io);
        let now = clock();
        let mut env = Env { settings: &mut settings, trace_flags: trace, logger: &logger, clock: &clock };
        let mut done = true;
        match op {
            Op::Usb(kind) => port
                .handle_usb_frame(kind, data, connected.then_some(&mut bt as &mut dyn Bluetooth), &mut usb, &env)
                .unwrap(),
            Op::Input => {
                done = port.handle_bt_input(data, now, &mut bt, &mut usb, companion, &mut env).unwrap().idle_timeout;
            }
            Op::Flush => done = port.flush_audio(&mut bt, &env).unwrap(),
            Op::Waveout => port.enqueue_waveout(&env).unwrap(),
            Op::RetryMic => port.retry_mic_open(&mut bt, &env).unwrap(),
            Op::FlushState => done = port.flush_pending_state(&mut bt, &env).unwrap(),
            Op::Apply => {
                let overrides = env.settings.apply_companion(companion);
                port.apply_companion(&companion.settings, overrides, &mut bt, &env).unwrap();
            }
            Op::FeatureReply => port.handle_feature_reply(data, &mut usb, &env).unwrap(),
            Op::Store => port.store_feature(data),
            Op::Cache(trace) => port.cache_feature(data, &mut usb, trace, &env).unwrap(),
            Op::Reset => port.reset().unwrap(),
            Op::Disconnect => port.on_disconnect(),
            Op::Persona(persona) => {
                port.persona = persona;
                port.persona_state = Default::default();
            }
            Op::Prime(chunks) => port.audio_prime_chunks = chunks,
            Op::Stats => io.event(5, port.audio_stats_json(now, env.settings).as_bytes()),
            Op::Status => companion.audio_status = port.audio_status(),
            Op::Settings => {
                io.event(6, &[port.battery_status.unwrap_or(0xff)]);
                let s = &env.settings;
                io.event(7, &[s.host_persona as u8, s.speaker_boost_db as u8, s.mic_allowed.into(),
                    s.mic_muted.into(), s.mute_led_enabled.into(), s.mic_volume_percent as u8]);
            }
        }
        let size = unsafe { cpp_bridge_take(cpp, out.as_mut_ptr(), out.len()) };
        let events = std::mem::take(&mut *io.events.borrow_mut());
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        if matches!(op, Op::Stats) {
            assert_eq!(text(&events[3..]), text(&out[3..size]), "seed {seed}");
        }
        assert!(events == out[..size], "seed {seed}, {op:?}: rust {events:02x?}\ncpp {:02x?}", &out[..size]);
        assert_eq!(done, expected, "seed {seed}, {op:?} result");
        assert_eq!(BASE_NS + ns.get(), unsafe { cpp_now() }, "seed {seed}, {op:?} clock");
        let wake = port.next_wakeup(clock()).map_or(-1, |at| at.saturating_duration_since(clock()).as_nanos() as i64);
        assert_eq!(wake, unsafe { cpp_bridge_wakeup(cpp) }, "seed {seed}, wakeup after {op:?}");
        match events.first() {
            Some(1) if events[1..3] == 398u16.to_le_bytes() => seen.full += 1,
            Some(1) if events[1..3] == 206u16.to_le_bytes() => seen.haptics_only += 1,
            Some(36) => seen.mic_frames += 1,
            _ => {}
        }
    };

    run(Op::Usb(FrameType::UsbInterface), &[1, 1, 1, 0], true, &mut companion, &mut port);
    for step in 0..steps {
        if step % (if steady { 1300 } else { 500 }) == 0 {
            loud = if steady { rng.pick(&[0, 1, 1, 3]) } else { rng.below(4) };
            stalled = steady && rng.below(4) == 0;
        }
        // USB delivers a bit faster than the wall clock here at times, so the
        // queue both fills and runs dry.
        let advance = rng.pick(if stalled { &[0, 0, 0, 300_000] } else { &[0, 1_000_000, 3_000_000, 5_000_000, 12_000_000] })
            + if rng.below(3000) == 0 { rng.pick(&[1_500, 70_000]) * 1_000_000 } else { 0 };
        ns.set(ns.get() + advance);
        unsafe { cpp_set_time(BASE_NS + ns.get()) };
        let connected = rng.below(200) != 0;
        match if steady && rng.flag() { 0 } else { rng.below(100) } {
            0..=44 => {
                let (kind, data) = usb_frame(&mut rng, &mut phase, loud, steady);
                run(Op::Usb(kind), &data, connected, &mut companion, &mut port);
            }
            45..=84 => {
                let data = bt_input(&mut rng, &mut held);
                run(Op::Input, &data, true, &mut companion, &mut port);
            }
            85..=89 => {
                let request = companion_request(&mut rng);
                let status = [1, 0xff, 0, 0];
                let (_, fields) = parse_command(&request).unwrap();
                let controllers = [vds_core::control::ControllerStatus { connected: true, ..Default::default() }];
                companion.handle_request(&fields, &db, &controllers, clock(), &NoLog).unwrap();
                let mut reply = [0; 4096];
                unsafe { cpp_core_request(core, request.as_ptr(), request.len(), status.as_ptr(), 0, reply.as_mut_ptr(), reply.len()) };
                run(Op::Apply, &[], true, &mut companion, &mut port);
                run(Op::Settings, &[], true, &mut companion, &mut port);
            }
            90 => {
                let mut report: [u8; 41] = rng.bytes();
                report[0] = rng.pick(&[0x05, 0x09, 0x20, 0x81]);
                let op = rng.pick(&[Op::FeatureReply, Op::Store, Op::Cache(false), Op::Cache(true)]);
                let size = rng.pick(&[41, 41, 20, 0]);
                run(op, &report[..size], true, &mut companion, &mut port);
            }
            91..=93 => {
                run(Op::Stats, &[], true, &mut companion, &mut port);
                run(Op::Status, &[], true, &mut companion, &mut port);
                let mut reply = [0; 4096];
                let request = r#"{"command":"companion","op":"get","report_id":[8]}"#;
                let size = unsafe { cpp_core_request(core, request.as_ptr(), request.len(), [1, 0xff, 0, 0].as_ptr(), 0, reply.as_mut_ptr(), reply.len()) };
                let (_, fields) = parse_command(request).unwrap();
                let rust = companion.handle_request(&fields, &db, &[], clock(), &NoLog).unwrap();
                assert_eq!(rust.as_bytes(), &reply[..size], "audio status");
            }
            94 if rng.below(20) == 0 => {
                let op = rng.pick(&[
                    Op::Reset, Op::Disconnect, Op::Prime(2), Op::Prime(4),
                    Op::Persona(HostPersona::DualSense), Op::Persona(HostPersona::DualSense),
                    Op::Persona(HostPersona::Ds4), Op::Persona(HostPersona::Xbox360),
                ]);
                run(op, &[], true, &mut companion, &mut port);
            }
            _ => {}
        }
        // What the event loops do on every wakeup.
        for op in [Op::Waveout, Op::Flush, Op::RetryMic, Op::FlushState] {
            run(op, &[], true, &mut companion, &mut port);
        }
    }
    unsafe {
        cpp_bridge_free(cpp);
        cpp_core_free(core);
    }
    let (cpp, rust) = (log_lines(&cpp_log), log_lines(&rust_log));
    for (index, (cpp, rust)) in cpp.iter().zip(&rust).enumerate() {
        assert_eq!(cpp, rust, "seed {seed}, log line {index}");
    }
    assert_eq!(cpp.len(), rust.len(), "seed {seed}");
    // Which kinds of line came up, ignoring numbers.
    seen.log.extend(rust.iter().map(|line| {
        let words: Vec<_> = line.split([' ', '=']).filter(|word| !word.contains(|c: char| c.is_ascii_digit())).collect();
        words.join(" ")
    }));
    std::fs::remove_dir_all(&dir).unwrap();
}

const SHARDS: u64 = 8;
const SESSIONS: u64 = 64;

/// One shard: runs its sessions and prints what they covered.
fn shard(index: u64) {
    let mut seen = Seen::default();
    // Odd and even seeds (steady sessions) go to every shard.
    for seed in (1..=SESSIONS).filter(|seed| seed / 2 % SHARDS == index) {
        session(seed, 4000, &mut seen);
    }
    println!("COUNT {} {} {}", seen.full, seen.haptics_only, seen.mic_frames);
    seen.log.iter().for_each(|line| println!("LINE {line}"));
}

/// The C++ keeps its clock and settings in globals, so sessions run in
/// parallel processes rather than threads.
#[test]
fn bridge_sessions() {
    if let Ok(index) = std::env::var("BRIDGE_SHARD") {
        return shard(index.parse().unwrap());
    }
    let shards: Vec<_> = (0..SHARDS)
        .map(|index| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "bridge_sessions", "--nocapture"])
                .env("BRIDGE_SHARD", index.to_string())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut covered = String::new();
    let mut counts = [0u64; 3];
    for shard in shards {
        let output = shard.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let line = text.lines().find_map(|line| line.split_once("COUNT ")).unwrap().1;
        for (total, count) in counts.iter_mut().zip(line.split(' ')) {
            *total += count.parse::<u64>().unwrap();
        }
        covered += &text;
    }
    println!("{counts:?} full, haptics-only, mic frames");
    for text in [
        "idle for", "first packet after", "first sound after", "mic packets while closed", "mic decode failed",
        "malformed mic", "open re-sent count", "(Mute button)", "headphones plugged", "headphones unplugged",
        "headset mic", "deferred BT", "still blocked", "coalesced", "flushed pending", "already pending",
        "dropped BT", "haptics burst end", "queued WebHID", "waveout target headphone", "slow input write",
        "input gap", "input summary", "ignored BT input", "write queue full", "malformed USB", "slow audio_bt_send",
        "unsupported output report", "hid out changed", "feature get", "feature set", "mic forwarded",
    ] {
        assert!(covered.contains(text), "never logged {text:?}");
    }
    assert!(counts.iter().all(|count| *count > 1000), "{counts:?}");
}
