// SPDX-License-Identifier: AGPL-3.0-only
//! Compares the shared modules with the app's original TypeScript, run by
//! node, on random and damaged input.
#![cfg(unix)]

mod backend;
mod bridge;
mod release;
mod system;

use app_core::modifiers::{InputState, ModifierEvaluator, Resolved};
use app_core::protocol::{self as p, ChordStarter, ProtocolError, RemapButton};
use app_core::settings::Settings;
use app_core::settings_store::SettingsStore;
use app_core::switcher::{StateSwitcher, Switch};
use app_core::trigger_profiles::{self as t, KNOWN_BUTTONS, TriggerProfile};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// xorshift64*
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 16
    }
    fn below(&mut self, limit: usize) -> usize {
        self.next() as usize % limit
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }
}

fn original_folder() -> PathBuf {
    std::env::var_os("OPENDS5_TS_DIR").map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../OpenDS5/ds5-bridge/companion"))
}

/// Bundles the script with the original sources, then asks it everything.
fn ask_original(name: &str, requests: &[Value]) -> Vec<Value> {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let original = original_folder();
    let bundle = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.mjs"));
    let status = Command::new(original.join("node_modules/.bin/esbuild"))
        .arg(here.join("tests/original/original.mjs"))
        .args(["--bundle", "--platform=node", "--format=esm", "--log-level=warning"])
        .arg(format!("--alias:ORIGINAL={}", original.display()))
        .arg(format!("--alias:node:child_process={}", here.join("tests/original/stubs/child_process.mjs").display()))
        .arg(format!("--alias:node-hid={}", here.join("tests/original/stubs/hid.mjs").display()))
        // node:sqlite is loaded with `require`.
        .arg("--banner:js=import { createRequire } from 'node:module'; const require = createRequire(import.meta.url);")
        .arg(format!("--outfile={}", bundle.display()))
        .status()
        .expect("esbuild from the original app's node_modules");
    assert!(status.success());
    let mut node = Command::new("node")
        .arg(bundle)
        // A scripted controller, and no helper programs.
        .envs([("DS5_BRIDGE_MOCK_CONTROLLER", "1"), ("VITEST", "true")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = node.stdin.take().unwrap();
    let lines: String = requests.iter().map(|request| format!("{request}\n")).collect();
    let writer = std::thread::spawn(move || stdin.write_all(lines.as_bytes()));
    let output = node.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    let answers: Vec<_> =
        output.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(answers.len(), requests.len());
    answers
}

/// The first place where two values differ.
fn difference(ours: &Value, original: &Value, path: String) -> Option<String> {
    match (ours, original) {
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => (a.iter().zip(b).enumerate())
            .find_map(|(i, (a, b))| difference(a, b, format!("{path}[{i}]"))),
        (Value::Object(a), Value::Object(b)) if a.len() == b.len() && a.keys().all(|key| b.contains_key(key)) => {
            a.iter().find_map(|(key, a)| difference(a, &b[key], format!("{path}.{key}")))
        }
        _ => (ours != original).then(|| format!("{path}: ours {ours}, original {original}")),
    }
}

#[track_caller]
fn compare(requests: &[Value], original: &[Value], ours: impl Fn(&Value) -> Value) {
    for (request, original) in requests.iter().zip(original) {
        let ours = ours(request);
        if let Some(difference) = difference(&ours, original, String::new()) {
            panic!("{difference}\nrequest: {request:.3000}");
        }
    }
}

fn result<T: Serialize>(result: Result<T, ProtocolError>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "error": error.message }),
    }
}

fn bytes(value: &Value) -> Vec<u8> {
    value.as_array().unwrap().iter().map(|byte| byte.as_u64().unwrap() as u8).collect()
}

#[test]
fn reports() {
    const KINDS: [(&str, u8); 8] = [
        ("status", 1), ("ack", 3), ("ackOlder", 3), ("audioDebug", 5), ("audioStats", 6),
        ("audioStatus", 8), ("triggerTrace", 9), ("feedbackTrace", 10),
    ];
    let mut random = Random(1);
    let mut requests = vec![json!({ "op": "buttons" })];
    for _ in 0..40_000 {
        let (kind, id) = random.pick(&KINDS);
        let mut report: Vec<u8> = (0..64).map(|_| {
            // Small values are common, as in real reports.
            if random.chance(50) { random.below(4) as u8 } else { random.next() as u8 }
        }).collect();
        report[..7].copy_from_slice(&[id, b'D', b'S', b'5', b'B', 1, 16]);
        report[8] = random.pick(&[report[8], 14, 24, 25, 38, 40]);
        match random.below(40) {
            0 => report[random.next() as usize % 7] = random.next() as u8,
            1 => report.truncate(63),
            2 => report[6] = random.below(18) as u8,
            _ => {}
        }
        requests.push(json!({ "op": "parse", "kind": kind, "report": report }));
    }
    for result in 0..=255 {
        requests.push(json!({ "op": "ack", "result": result }));
    }
    let starters = ["ps", "lfn", "rfn", "mute"];
    for _ in 0..2_000 {
        let payload: Vec<u8> = (0..random.below(60)).map(|_| random.next() as u8).collect();
        requests.push(json!({
            "op": "command", "id": random.below(256), "sequence": random.below(256),
            "value": random.below(65536), "payload": payload, "minor": random.below(17),
        }));
        let chords: Vec<_> = (0..random.below(20))
            .map(|_| json!([random.pick(&starters), random.pick(&RemapButton::ALL)]))
            .collect();
        requests.push(json!({ "op": "chords", "chords": chords }));
    }
    let original = ask_original("reports", &requests);
    compare(&requests, &original, |request| match request["op"].as_str().unwrap() {
        "parse" => {
            let report = &bytes(&request["report"]);
            match request["kind"].as_str().unwrap() {
                "status" => result(p::parse_status(report)),
                "ack" => result(p::parse_ack(report, false)),
                "ackOlder" => result(p::parse_ack(report, true)),
                "audioDebug" => result(p::parse_audio_debug(report)),
                "audioStats" => result(p::parse_audio_stats(report)),
                "audioStatus" => result(p::parse_audio_status(report)),
                "triggerTrace" => result(p::parse_trigger_trace(report)),
                _ => result(p::parse_feedback_trace(report)),
            }
        }
        "ack" => {
            let code = request["result"].as_u64().unwrap() as u8;
            json!([p::ack_name(code), p::ack_message(code)])
        }
        "command" => {
            let number = |key: &str| request[key].as_u64().unwrap();
            json!(p::command_report(
                number("id") as u8, number("sequence") as u8, number("value") as u16,
                &bytes(&request["payload"]), number("minor") as u8,
            ).to_vec())
        }
        "chords" => {
            let chords: Vec<(ChordStarter, RemapButton)> =
                serde_json::from_value(request["chords"].clone()).unwrap();
            json!(p::chord_bindings(&chords))
        }
        _ => {
            let starters = [ChordStarter::Ps, ChordStarter::Lfn, ChordStarter::Rfn, ChordStarter::Mute];
            json!(RemapButton::ALL.map(|button| json!([
                button, button as u8, button.chord_assignable(),
                starters.map(|starter| p::chord_allowed(starter, button)),
            ])))
        }
    });
}

fn random_effect(random: &mut Random) -> Value {
    let mut percent = || random.below(101);
    let (a, b, c, d) = (percent(), percent(), percent(), percent());
    let zones: Vec<_> = (0..10).map(|_| percent()).collect();
    let hz = 1 + random.below(255);
    match random.below(8) {
        0 => json!({ "mode": "off" }),
        1 => json!({ "mode": "feedback", "startPercent": a, "forcePercent": b, "wallPercent": c }),
        2 => json!({ "mode": "weapon", "startPercent": a, "wallPercent": b, "forcePercent": c }),
        3 => json!({ "mode": "vibration", "startPercent": a, "forcePercent": b }),
        4 => json!({ "mode": "vibration", "startPercent": a, "forcePercent": b, "frequencyHz": hz }),
        5 => json!({ "mode": "multi-feedback", "zones": zones }),
        6 => json!({ "mode": "slope", "startPercent": a / 2, "endPercent": 51 + b / 3,
            "startForcePercent": c, "endForcePercent": d }),
        _ => json!({ "mode": "multi-vibration", "frequencyHz": hz, "zones": zones }),
    }
}

fn random_slots(random: &mut Random) -> Value {
    let mut slot = || {
        let base = if random.chance(30) { Value::Null } else { random_effect(random) };
        let modifiers: Vec<_> = (0..random.below(4)).map(|_| {
            let when = match random.below(6) {
                0 => json!({ "source": "input", "condition": "trigger-full-pull" }),
                1 => json!({ "source": "input", "condition": "button-held", "button": random.pick(&KNOWN_BUTTONS) }),
                2 => json!({ "source": "input", "condition": "rapid-fire", "pressesPerSecond": 1 + random.below(4) }),
                3 => json!({ "source": "audio", "condition": "loud", "extra": [1.5, null] }),
                4 => json!({ "source": "input", "condition": "trigger-held-over" }),
                _ => json!({ "source": "input", "condition": "trigger-held-over",
                    "threshold": random.below(256), "ms": random.below(300) }),
            };
            json!({ "when": when, "effect": random_effect(random) })
        }).collect();
        json!({ "base": base, "modifiers": modifiers })
    };
    json!({ "l2": slot(), "r2": slot() })
}

fn random_profile(random: &mut Random) -> Value {
    let mut profile = json!({
        "version": 1, "id": "game", "name": "Game",
        "match": { "processNames": ["game.exe"], "windowTitles": [] },
        "triggers": random_slots(random), "updatedAtMs": random.below(1 << 40),
    });
    if random.chance(70) {
        let count = 1 + random.below(5);
        let names: Vec<String> = (0..count).map(|i| format!("state {i}")).collect();
        let states: Vec<_> = names.iter()
            .map(|name| json!({ "name": name, "triggers": random_slots(random) })).collect();
        profile["states"] = json!(states);
        if random.chance(85) {
            let mut rules = Vec::new();
            for _ in 0..random.below(6) {
                let mut rule = json!({ "button": random.pick(&KNOWN_BUTTONS), "action": "cycle" });
                if random.chance(50) {
                    rule["action"] = json!("select");
                    rule["state"] = json!(random.pick(&names));
                }
                if random.chance(25) {
                    rule["while"] = json!(random.pick(&KNOWN_BUTTONS));
                }
                rules.push(rule);
            }
            let mut switching = json!({ "rules": rules });
            if random.chance(40) {
                switching["defaultState"] = json!(random.pick(&names));
            }
            if random.chance(50) {
                switching["menuButtons"] = json!([random.pick(&["options", "create", "ps"])]);
                if random.chance(60) {
                    switching["menuTimeoutMs"] = json!(random.below(1500));
                }
            }
            if random.chance(50) {
                let sectors: Vec<_> = (0..2 + random.below(7))
                    .map(|_| random.chance(75).then(|| random.pick(&names))).collect();
                let mut wheel = json!({
                    "button": random.pick(&["l1", "r1", "l3"]), "thresholdPercent": 1 + random.below(100),
                    "angleOffsetDeg": random.below(360), "sectors": sectors,
                });
                if random.chance(50) {
                    let mut spans = vec![10; sectors.len()];
                    for _ in 0..360 - 10 * spans.len() {
                        let index = random.below(spans.len());
                        spans[index] += 1;
                    }
                    wheel["sectorSpansDeg"] = json!(spans);
                }
                switching["stickWheel"] = wheel;
            }
            profile["switching"] = switching;
        }
    }
    if random.chance(50) {
        profile["meta"] = json!({
            "game": "G", "author": "é", "source": random.pick(&["library", "import"]),
            "tier": random.pick(&["verified", "community"]), "libraryFile": "my-game.json",
            "origin": { "kind": "port", "from": "a mod" },
        });
    }
    profile
}

/// Changes one random spot of `value`.
fn damage(random: &mut Random, value: &mut Value) {
    let junk = |random: &mut Random| random.pick(&[
        Value::Null, json!(true), json!(0), json!(-1), json!(5.0), json!(5.5), json!(101),
        json!(256), json!(1e30), json!(""), json!("x"), json!("select"), json!("cycle"), json!("slope"),
        json!("state 0"), json!("state 1"), json!("l1"), json!("options"), json!("a/b.json"),
        json!("x".repeat(33)), json!("é".repeat(501)), json!("😀".repeat(16)), json!([]), json!([1, null, "a", [2, 3]]),
        json!({}), json!({ "mode": "off" }), json!(["l1", "ps"]),
    ]);
    match value {
        Value::Object(map) if !map.is_empty() && random.chance(85) => {
            let key = map.keys().nth(random.below(map.len())).unwrap().clone();
            match random.below(12) {
                0 => {
                    map.shift_remove(&key);
                }
                1 => {
                    map.insert(random.pick(&["extra", "wallPercent", "state", "frequencyHz"]).into(), junk(random));
                }
                _ => damage(random, map.get_mut(&key).unwrap()),
            }
        }
        Value::Array(items) if !items.is_empty() && random.chance(85) => {
            let index = random.below(items.len());
            match random.below(8) {
                0 => {
                    items.remove(index);
                }
                1 => {
                    let copy = items[index].clone();
                    items.resize(items.len() + random.pick(&[1, 1, 17]), copy);
                }
                _ => damage(random, &mut items[index]),
            }
        }
        value => *value = junk(random),
    }
}

/// `5.0` and `5` are one number to JavaScript.
fn plain(value: Value) -> Value {
    match value {
        Value::Number(_) => app_core::js::number(&value).map_or(value, Value::Number),
        Value::Array(items) => items.into_iter().map(plain).collect(),
        Value::Object(map) => map.into_iter().map(|(k, v)| (k, plain(v))).collect::<Map<_, _>>().into(),
        value => value,
    }
}

#[test]
fn profile_validation() {
    let mut random = Random(2);
    let mut requests = Vec::new();
    for _ in 0..30_000 {
        let mut profile = random_profile(&mut random);
        for _ in 0..random.pick(&[0, 1, 1, 1, 2]) {
            damage(&mut random, &mut profile);
        }
        requests.push(json!({ "op": "validate", "profile": profile }));
    }
    let names = ["Default", "", "Élan Vital", "GTA V!", "  --a  b--", "game", "İ", "日本", "A_1"];
    for _ in 0..500 {
        let existing: Vec<_> = (0..random.below(6))
            .map(|_| random.pick(&["game", "game-2", "game-3", "gta-v", "-2", "default-2", "a-b"])).collect();
        requests.push(json!({ "op": "id", "name": random.pick(&names), "existing": existing }));
    }
    let original = ask_original("validation", &requests);
    let valid = original.iter().filter(|answer| answer.get("ok").is_some()).count();
    let mut errors: Vec<_> = original.iter().filter_map(|answer| answer.get("error")?.as_str())
        .map(|error| error.replace(|c: char| c.is_ascii_digit(), "#")).collect();
    errors.sort();
    errors.dedup();
    println!("{valid} valid, {} different errors", errors.len());
    assert!(valid > 5_000 && errors.len() > 200);
    compare(&requests, &original, |request| match request["op"].as_str().unwrap() {
        "validate" => match t::validate(&request["profile"]) {
            Ok(profile) => {
                // Our own files must load again as they are.
                let text = serde_json::to_string(&profile).unwrap();
                assert_eq!(serde_json::from_str::<TriggerProfile>(&text).unwrap(), profile);
                plain(json!({ "ok": profile, "describe": t::describe(&profile) }))
            }
            Err(error) => json!({ "error": error }),
        },
        _ => {
            let name = request["name"].as_str().unwrap();
            let existing = request["existing"].as_array().unwrap();
            let existing: Vec<&str> = existing.iter().map(|id| id.as_str().unwrap()).collect();
            json!([t::slugify(name), t::unique_id(name, existing.iter().copied())])
        }
    });
}

fn input_state(input: &Value) -> InputState {
    let byte = |key: &str| input[key].as_u64().unwrap() as u8;
    let held = input["buttons"].as_array().unwrap();
    InputState {
        timestamp_ms: input["timestampMs"].as_f64().unwrap(),
        l2: byte("l2"), r2: byte("r2"), lx: byte("lx"), ly: byte("ly"),
        buttons: KNOWN_BUTTONS.into_iter().filter(|button| held.contains(&json!(button))).collect(),
    }
}

#[test]
fn playing() {
    let mut random = Random(3);
    let mut requests = Vec::new();
    for _ in 0..1_500 {
        let mut now = 1000;
        let mut buttons = BTreeSet::new();
        let (mut l2, mut r2, mut lx, mut ly) = (0, 0, 128, 128);
        let profile = loop {
            let profile = random_profile(&mut random);
            if let Ok(profile) = t::validate(&profile) {
                break profile;
            }
        };
        let inputs: Vec<_> = (0..150).map(|_| {
            now += random.pick(&[4, 4, 30, 200]);
            if random.chance(50) {
                let button = random.pick(&KNOWN_BUTTONS);
                if !buttons.remove(button) {
                    buttons.insert(button);
                }
            }
            for trigger in [&mut l2, &mut r2] {
                if random.chance(25) {
                    *trigger = random.pick(&[0, 100, 127, 128, 200, 249, 250, 255]);
                }
            }
            if random.chance(40) {
                (lx, ly) = (random.below(256), random.below(256));
            }
            json!({ "timestampMs": now, "l2": l2, "r2": r2, "lx": lx, "ly": ly, "buttons": buttons })
        }).collect();
        requests.push(json!({
            "op": "play", "profile": profile, "inputs": inputs,
            "select": ["state 1", "nope", "", "state 0"],
        }));
    }
    let original = ask_original("playing", &requests);
    compare(&requests, &original, |request| {
        let profile = t::validate(&request["profile"]).unwrap();
        let mut evaluator = ModifierEvaluator::default();
        evaluator.set_triggers(Some(profile.triggers.clone()));
        let mut switcher = StateSwitcher::default();
        switcher.set_profile(Some(profile));
        let switched = |s: Switch| json!({
            "index": s.index, "changed": s.changed, "menuSuspended": s.menu_suspended,
        });
        let show = |s: &StateSwitcher| json!([s.active_index(), s.active_state_name(), s.has_rules()]);
        let steps: Vec<_> = request["inputs"].as_array().unwrap().iter().map(|input| {
            let input = input_state(input);
            let result = switcher.update(&input);
            let Resolved { l2, r2 } = evaluator.update(&input);
            json!([switched(result), { "l2": l2, "r2": r2 }, show(&switcher)])
        }).collect();
        let selects: Vec<_> = request["select"].as_array().unwrap().iter().map(|name| {
            let result = switcher.select(name.as_str().unwrap());
            json!([switched(result), show(&switcher), switcher.active_triggers()])
        }).collect();
        json!([steps, selects])
    });
}

/// Values some setting accepts, or nearly.
fn setting_value(random: &mut Random) -> Value {
    let words = [
        "custom", "quiet", "no-speaker", "lights-off", "light", "kiwi", "bubble-gum", "250", "500",
        "xbox", "ds4", "dualsense", "replace", "controller-audio", "deep", "wide", "subtle",
        "strong", "soft", "sharp", "tight", "long", "keyboard", "chord", "hold", "weapon",
        "vibration", "#ABCDEF", "#12345", "#12345g", "default", "one", "game:two", " padded ", "",
    ];
    match random.below(10) {
        0..4 => json!(random.chance(50)),
        4..6 => json!(random.pick(&[-1i64, 0, 1, 2, 3, 4, 7, 16, 64, 75, 100, 125, 150, 200, 500, 501, 1 << 40])),
        6 => json!(random.pick(&[-0.5, 0.5, 1.5, 2.0, 74.5, 99.49, 150.0])),
        7..9 => json!(random.pick(&words)),
        _ => json!(null),
    }
}

fn random_source(random: &mut Random) -> Value {
    json!({
        "kind": "app-session", "processId": random.pick(&[json!(0), json!(12.5), json!(-3), json!(4000)]),
        "displayName": random.pick(&["", " Game ", "Game"]), "executableName": random.pick(&["", "game.exe"]),
        "processPath": random.pick(&[" ", "/bin/game"]), "sessionIdentifier": random.pick(&["", "id"]),
    })
}

fn random_settings(random: &mut Random, keys: &[String]) -> Map<String, Value> {
    let mut update = Map::new();
    for _ in 0..random.below(8) {
        update.insert(random.pick(keys), setting_value(random));
    }
    if random.chance(20) {
        update.insert("audioReactiveHapticsSource".into(), random_source(random));
    }
    update
}

const PROFILE_IDS: [&str; 7] = ["default", "custom", "one", " one", "two", "game:two", "game:one"];

fn random_mapping(random: &mut Random) -> Value {
    let pairs = (0..random.below(5)).map(|_| {
        let button = json!(random.pick(&RemapButton::ALL)).as_str().unwrap().to_owned();
        (button, json!(random.pick(&RemapButton::ALL)))
    });
    Value::Object(pairs.collect())
}

fn random_functions(random: &mut Random) -> Value {
    (0..random.below(5)).map(|_| {
        let mut function = json!({
            "id": random.pick(&["f1", "f2", " f1 ", ""]),
            "name": random.pick(&["Short", "", "A name that is much too long"]),
            "type": random.pick(&["keyboard", "media", "controller-setting", "other"]),
            "keys": (0..random.below(6)).map(|_| random.pick(&["ctrl", " a ", "", "\u{feff}b"])).collect::<Vec<_>>(),
            "action": random.pick(&["mute", "volume-up", "haptics-up", "persona-ds4", "mic-down", "x"]),
        });
        if random.chance(80) {
            function["stepPercent"] = random.pick(&[
                json!(5), json!(200), json!(2.5), json!(null), json!("15"), json!(" 0x10 "), json!("1e1"),
                json!("inf"), json!("x"), json!(""), json!(true), json!([7]), json!([]), json!({}), json!("Infinity"),
            ]);
        }
        function
    }).collect()
}

fn random_assignments(random: &mut Random) -> Value {
    (0..random.below(20)).map(|_| json!({
        "id": random.pick(&["a", "b", "", " "]), "kind": random.pick(&["chord", "chord", "chord", "x"]),
        "starter": random.pick(&["ps", "lfn", "rfn", "mute", "l1"]),
        "button": random.pick(&RemapButton::ALL), "functionId": random.pick(&["f1", "f2", "function-1"]),
    })).collect()
}

fn random_file(random: &mut Random, keys: &[String]) -> Value {
    let mut file = random_settings(random, keys);
    let names = ["One", " Two ", "", "Custom", "Custom Profile 1", "A profile name that ends in a space at letter 48 or so", "ééé"];
    let profile = |random: &mut Random| {
        (random.pick(&PROFILE_IDS), random.pick(&names))
    };
    let profiles: Vec<_> = (0..random.below(5)).map(|_| {
        let (id, name) = profile(random);
        json!({ "id": id, "name": name, "settings": random_settings(random, keys) })
    }).collect();
    let remaps: Vec<_> = (0..random.below(4)).map(|_| {
        let (id, name) = profile(random);
        json!({ "id": id, "name": name, "mappings": random_mapping(random) })
    }).collect();
    file.extend([
        ("controllerProfiles".into(), json!(profiles)),
        ("buttonRemappingProfiles".into(), json!(remaps)),
        ("selectedControllerProfileId".into(), json!(random.pick(&PROFILE_IDS))),
        ("selectedButtonRemappingProfileId".into(), json!(random.pick(&PROFILE_IDS))),
        ("defaultControllerProfileDeleted".into(), json!(random.chance(50))),
        ("buttonRemappingDraft".into(), random_mapping(random)),
        ("chordFunctions".into(), random_functions(random)),
        ("chordAssignments".into(), random_assignments(random)),
        ("gameProfileLinks".into(), json!({ "one": "custom", "": "x", "two": random.pick(&["", "one"]) })),
        ("skippedUpdateVersions".into(), json!(["1.2.3", "", 4])),
        ("settingsSchemaVersion".into(), random.pick(&[json!(null), json!(2), json!(2.9), json!(3), json!(9)])),
        ("speakerGainLevel".into(), json!(random.pick(&[1, 4, 4, 9]))),
    ]);
    if random.chance(40) {
        file.insert("customProfile".into(), json!(random_settings(random, keys)));
    }
    Value::Object(file)
}

fn random_step(random: &mut Random, keys: &[String]) -> Value {
    let id = random.pick(&PROFILE_IDS);
    let name = random.pick(&["New", "", "  ", " Custom Profile 2 ", "One"]);
    match random.below(24) {
        0..6 => json!(["update", random_settings(random, keys)]),
        6 | 7 => json!(["applyPreset", random.pick(&["custom", "quiet", "balanced"]), random_settings(random, keys)]),
        8 => json!(["restoreDefaults"]),
        9 => json!(["selectControllerProfile", id]),
        10 => json!(["saveControllerProfile", name]),
        11 => json!(["updateControllerProfile", id]),
        12 => json!(["ensureControllerProfile", id, name]),
        13 => json!(["removeControllerProfile", id]),
        14 => json!(["renameControllerProfile", id, name]),
        15 => json!(["deleteControllerProfile", id]),
        16 => json!(["setButtonRemap", random.pick(&RemapButton::ALL), random.pick(&RemapButton::ALL)]),
        17 => json!(["selectButtonRemappingProfile", id]),
        18 => json!(["saveButtonRemappingProfile", name]),
        19 => json!(["updateButtonRemappingProfile", id]),
        20 => json!(["ensureButtonRemappingProfile", id, name]),
        21 => json!(["removeButtonRemappingProfile", id]),
        22 => json!(["renameButtonRemappingProfile", id, name]),
        _ => json!([random.pick(&["deleteButtonRemappingProfile", "restoreButtonRemappingDefaults"]), id]),
    }
}

fn take_step(store: &mut SettingsStore, step: &Value, now: &mut u64) -> Settings {
    let text = |index: usize| step[index].as_str().unwrap_or_default();
    let (id, name) = (text(1), text(2));
    let mut time = || {
        *now += 1;
        *now
    };
    let button = |index: usize| serde_json::from_value(step[index].clone()).unwrap();
    match text(0) {
        "update" => store.update(step[1].clone()),
        "applyPreset" => store.apply_preset(serde_json::from_value(step[1].clone()).unwrap(), step[2].clone()),
        "restoreDefaults" => store.restore_defaults(),
        "selectControllerProfile" => store.select_controller_profile(id),
        "saveControllerProfile" => store.save_controller_profile(Some(id), time()),
        "updateControllerProfile" => store.update_controller_profile(id),
        "ensureControllerProfile" => store.ensure_controller_profile(id, name),
        "removeControllerProfile" => store.remove_controller_profile(id),
        "renameControllerProfile" => store.rename_controller_profile(id, name),
        "deleteControllerProfile" => store.delete_controller_profile(id),
        "setButtonRemap" => store.set_button_remap(button(1), button(2)),
        "selectButtonRemappingProfile" => store.select_remapping_profile(id),
        "saveButtonRemappingProfile" => store.save_remapping_profile(Some(id), time()),
        "updateButtonRemappingProfile" => store.update_remapping_profile(id),
        "ensureButtonRemappingProfile" => store.ensure_remapping_profile(id, name),
        "removeButtonRemappingProfile" => store.remove_remapping_profile(id),
        "renameButtonRemappingProfile" => store.rename_remapping_profile(id, name),
        "deleteButtonRemappingProfile" => store.delete_remapping_profile(id),
        "restoreButtonRemappingDefaults" => store.restore_remapping_defaults(),
        other => panic!("{other}"),
    }.unwrap().clone()
}

/// Files as earlier versions, other programs and accidents leave them, then a
/// user changing things. In parts, which run side by side.
fn settings(part: u64) {
    let mut random = Random(40 + part);
    let defaults = json!(Settings::default());
    let keys: Vec<String> = defaults.as_object().unwrap().keys().cloned().collect();
    let mut requests: Vec<_> = ["", "null", "[]", "7", "{", "{}"].iter()
        .map(|file| json!({ "op": "settings", "file": file, "steps": [["updateControllerProfile", "x"], ["restoreDefaults"]] }))
        .collect();
    for i in 0..1_000 {
        let mut file = random_file(&mut random, &keys);
        for _ in 0..random.pick(&[0, 0, 1, 3]) {
            damage(&mut random, &mut file);
        }
        let steps: Vec<_> = (0..if i % 4 == 0 { 10 } else { 0 })
            .map(|_| random_step(&mut random, &keys)).collect();
        // Process numbers that large do not exist.
        let file = file.to_string().replace("\"processId\":1e+30", "\"processId\":1").replace("\"processId\":1e30", "\"processId\":1");
        requests.push(json!({ "op": "settings", "file": file, "steps": steps }));
    }
    let original = ask_original(&format!("settings-{part}"), &requests);
    let folder = std::env::temp_dir().join(format!("opends5-settings-{}-{part}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("settings.json");
    compare(&requests, &original, |request| {
        std::fs::write(&path, request["file"].as_str().unwrap()).unwrap();
        let mut store = SettingsStore::open(&folder);
        let mut settings = vec![store.get().clone()];
        let mut now = 1_700_000_000_000;
        let steps = request["steps"].as_array().unwrap();
        settings.extend(steps.iter().map(|step| take_step(&mut store, step, &mut now)));
        let mut saved = Value::Null;
        if !steps.is_empty() {
            saved = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            // Saved settings load again as they are.
            assert_eq!(SettingsStore::open(&folder).get(), store.get());
        }
        plain(json!([settings, saved]))
    });
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn settings_1() {
    settings(1);
}

#[test]
fn settings_2() {
    settings(2);
}

#[test]
fn settings_3() {
    settings(3);
}

#[test]
fn settings_4() {
    settings(4);
}
