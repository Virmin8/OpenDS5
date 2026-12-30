// SPDX-License-Identifier: AGPL-3.0-only
//! Setup, updates, the tray, the support report and Linux' sound.

use super::backend::Folder;
use super::*;
use app_core::bridge::AudioHaptics;
use app_core::setup::{self, Reinstall, decide_reinstall};
use app_core::tray::{self, Action, Entry, Mark};
use app_core::update::{self, Install, Net, State, Updater};
use app_core::vds::{Bluetooth, BluetoothMode, Controller, DaemonLog, Status};
use app_core::{linux_audio, sound, support};
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

#[test]
fn versions_and_lines() {
    let versions = ["1.8.0", "1.8", "v1.8.1", "1.8.0-beta.1", "1.8.0-beta-2", "1.10.0", "1.9.9", "2", "x", "1.8.0rc", "1.8.0-alpha", ""];
    let pairs: Vec<_> = versions.iter().flat_map(|a| versions.iter().map(move |b| json!([a, b]))).collect();
    let lines = json!([
        r#"{"event":"plan","total":2,"steps":["a","b"],"log":"/x"}"#, r#"  {"event":"step","index":0,"status":"start"} "#,
        r#"{"event":"step","status":"ok"}"#, r#"{"event":"done","exit":0}"#, r#"{"event":"done"}"#, r#"{"event":5}"#, "text", "", "[1]", "{",
    ]);
    let texts = json!([
        "ID=nixos", "ID=\"nixos\"\n", "NAME=x\nid='NixOS'  \n", "ID=arch\nID_LIKE=nixos", "VERSION_ID=nixos", "ID=nixosx", "", "ID=ä",
    ]);
    let times = [[0u64, 5], [10, 5], [5, 5 + 172_799_999], [5, 5 + 172_800_000]];
    let requests = [
        json!({ "op": "versions", "pairs": pairs }), json!({ "op": "setupLines", "lines": lines }),
        json!({ "op": "nixos", "texts": texts }), json!({ "op": "checkDue", "times": times }),
    ];
    let texts = |value: &Value| -> Vec<String> { serde_json::from_value(value.clone()).unwrap() };
    compare(&requests, &ask_original("versions", &requests), |request| match request["op"].as_str().unwrap() {
        "versions" => json!(pairs.iter().map(texts).map(|pair| update::compare_versions(&pair[0], &pair[1]) as i8).collect::<Vec<_>>()),
        "setupLines" => json!(texts(&lines).iter().map(|line| setup::progress(line)).collect::<Vec<_>>()),
        "nixos" => json!(texts(&request["texts"]).iter().map(|text| update::is_nixos(text)).collect::<Vec<_>>()),
        _ => json!(times.map(|[last, now]| update::is_check_due(last, now))),
    });
    let plan = "Plan:\n  1. Install vdsd\n  12. Load. It\n 3. no\n  x. no\n";
    assert_eq!(setup::plan_steps(plan), ["Install vdsd", "Load. It"]);

    let mut requests = Vec::new();
    for bundled in ["", "a"] {
        for recorded in ["", "a", "b"] {
            for installed in [None, Some("vhci_hcd"), Some("1.0")] {
                requests.push(json!({ "op": "reinstall", "input": {
                    "bundledHash": bundled, "recordedHash": recorded, "installedVersion": installed, "appVersion": "1.0",
                } }));
            }
        }
    }
    compare(&requests, &ask_original("reinstall", &requests), |request| {
        let text = |key: &str| request["input"][key].as_str();
        json!(match decide_reinstall(text("bundledHash").unwrap(), text("recordedHash").unwrap(), text("installedVersion"), "1.0") {
            Reinstall::No => "not-needed",
            Reinstall::Note => "adopt",
            Reinstall::Yes => "rebuild",
        })
    });
}

struct Fake(Value);

impl Net for Fake {
    fn text(&self, url: &str) -> app_core::Result<String> {
        if url.ends_with(".sha256") {
            return Ok(self.0["sum"].as_str().unwrap().into());
        }
        if self.0["status"] == 200 { Ok(self.0["release"].as_str().unwrap().into()) } else { Err("status".into()) }
    }

    fn download(&self, _url: &str, piece: &mut dyn FnMut(&[u8], u64, u64) -> app_core::Result<()>) -> app_core::Result<()> {
        let body = self.0["body"].as_str().unwrap().as_bytes();
        piece(&body[..5], 5, body.len() as u64)?;
        if self.0["stop"] == true {
            return Err("lost".into());
        }
        piece(&body[5..], body.len() as u64, body.len() as u64)
    }
}

#[test]
fn updates() {
    let mut random = Random(71);
    let folder = Folder::new("updates");
    let mut read_only = Vec::new();
    let requests: Vec<_> = (0..400).map(|index| {
        let kind = random.pick(&["appimage", "appimage", "appimage", "windows", "nixos", "package"]);
        let root = folder.0.join(index.to_string());
        let app = if kind == "windows" { root.join("downloads") } else { root.join("app/OpenDS5.AppImage") };
        if kind != "windows" {
            fs::create_dir_all(app.parent().unwrap()).unwrap();
            // Nothing replaces a folder that has something in it.
            if random.chance(10) {
                fs::create_dir_all(app.join("x")).unwrap();
            } else {
                fs::write(&app, "old").unwrap();
            }
            if random.chance(20) {
                read_only.push(app.parent().unwrap().to_owned());
            }
        }
        let bundle = root.join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        fs::write(bundle.join("SOURCE_HASH"), "hash\n").unwrap();
        let body = "the new version";
        let sum = Sha256::digest(body).iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let version = random.pick(&["1.12.0", "1.12.0", "1.11.0", "1.9.0", "2.0.0-beta"]);
        let name = random.pick(&["OpenDS5-1.12.0.AppImage", "OpenDS5-Companion-Setup-1.12.0.exe"]);
        let other = "OpenDS5-Companion-Setup-1.exe";
        let release = json!({
            "tag_name": format!("v{version}"), "draft": random.chance(5), "prerelease": random.chance(5),
            "body": random.pick(&[json!("Notes"), Value::Null]),
            "assets": [
                { "name": "notes.txt", "browser_download_url": "https://x/notes" }, { "name": name },
                { "name": name, "browser_download_url": "https://x/app", "size": body.len() },
                { "name": random.pick(&[format!("{name}.sha256"), format!("{name}.sha256"), "x".into()]), "browser_download_url": "https://x/app.sha256" },
                { "name": other, "browser_download_url": "https://x/other" }, { "name": format!("{other}.sha256"), "browser_download_url": "https://x/other.sha256" },
            ],
        });
        json!({
            "op": "update", "kind": kind, "app": app, "current": "1.11.0", "bundle": bundle, "body": body,
            "release": if random.chance(95) { release.to_string() } else { "{".into() },
            "status": if random.chance(95) { 200 } else { 404 },
            "sum": random.pick(&[format!("{sum}  file\n"), format!("{sum}\n"), "Not Found".into(), "0".repeat(64)]),
            "stop": random.chance(10), "skipped": if random.chance(10) { json!(["1.12.0"]) } else { json!([]) },
            "recorded": random.pick(&["hash", "hash", "old", ""]), "installed": random.pick(&[Value::Null, json!("vhci_hcd"), json!("1.11.0")]),
            "exit": random.pick(&[0, 0, 1]), "upgraded": random.chance(20),
            "events": [
                { "event": "step", "index": 1, "status": "start" }, { "event": "plan", "steps": ["One", "Two"] },
                { "event": "step", "index": 0, "status": "start" }, { "event": "step", "index": 0, "status": "ok" },
                { "event": "step", "index": 5, "status": "start" }, { "event": "done", "exit": 0 },
            ],
        })
    }).collect();
    let protect = |mode: u32| {
        for folder in &read_only {
            fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    let reset = || {
        for request in &requests {
            let app = Path::new(request["app"].as_str().unwrap());
            if app.is_file() {
                fs::write(app, "old").unwrap();
            }
        }
    };
    protect(0o555);
    let original = ask_original("updates", &requests);
    protect(0o755);
    reset();
    protect(0o555);
    let phases = |phase: &str| {
        original.iter().filter(|answer| answer[0].as_array().unwrap().iter().any(|state| state["phase"] == phase)).count()
    };
    for phase in ["offer", "notify", "readonly", "downloading", "verifying", "installing", "restart", "failed"] {
        assert!(phases(phase) > 5, "{phase}: {}", phases(phase));
    }
    let ours: Vec<_> = requests.iter().map(|request| {
        let text = |key: &str| request[key].as_str().unwrap();
        let app = PathBuf::from(text("app"));
        let states = Arc::new(Mutex::new(Vec::<State>::new()));
        let noted = states.clone();
        let install = match text("kind") {
            "appimage" => Install::AppImage(app.clone()),
            "windows" => Install::Windows(app.clone()),
            "nixos" => Install::NixOs,
            _ => Install::Package,
        };
        let changed = Box::new(move |state: &State| noted.lock().unwrap().push(state.clone()));
        let updater = Updater::new("1.11.0", install, Box::new(Fake(request.clone())), changed);
        let hash = setup::driver_hash(Path::new(text("bundle")));
        let hash = updater.update_driver(text("recorded"), hash, request["installed"].as_str(), |event| {
            request["events"].as_array().unwrap().iter().cloned().for_each(event);
            request["exit"].as_i64().unwrap() as i32
        });
        let skipped: Vec<String> = serde_json::from_value(request["skipped"].clone()).unwrap();
        let failed = updater.check(&skipped).is_err();
        if request["upgraded"] == true {
            updater.package_upgraded("9.9.9");
        }
        updater.start();
        let installer = updater.installer();
        let content = fs::read_to_string(installer.as_ref().unwrap_or(&app)).ok();
        updater.clean_up();
        let states = std::mem::take(&mut *states.lock().unwrap());
        json!([states, hash, failed, installer, content])
    }).collect();
    protect(0o755);
    for ((request, ours), mut original) in requests.iter().zip(ours).zip(original) {
        // The original does not tell an unreadable answer from an odd one.
        if request["status"] == 200 && request["release"] == "{" {
            original[2] = true.into();
        }
        if let Some(difference) = difference(&ours, &original, String::new()) {
            panic!("{difference}\nours: {ours}\noriginal: {original}\nrequest: {request}");
        }
    }

    let names = [
        &["opends5-bin-1.12.0-1"][..], &["zlib-1-1"], &["opends5-bin-debug-1.0-1"], &["opends5-bin-1.0"], &["opends5-bin-2.0.r1-3", "a"],
    ];
    let folders: Vec<_> = names.iter().enumerate().map(|(index, names)| {
        let database = folder.0.join(format!("pacman{index}/local"));
        names.iter().for_each(|name| fs::create_dir_all(database.join(name)).unwrap());
        database
    }).collect();
    let request = [json!({ "op": "packageVersions", "folders": folders })];
    compare(&request, &ask_original("packages", &request), |_| {
        json!(folders.iter().map(|folder| update::package_version(folder)).collect::<Vec<_>>())
    });
    // The original only knew its own package, not this one's.
    let renamed = folder.0.join("pacman/local");
    fs::create_dir_all(renamed.join("opends5-2.0.0-1")).unwrap();
    assert_eq!(update::package_version(&renamed).as_deref(), Some("2.0.0"));
    let mut watch = update::PackageWatch::new(folders[0].clone(), "1.11.0");
    let lock = folders[0].with_file_name("db.lck");
    fs::write(&lock, "").unwrap();
    assert_eq!(watch.check(), None);
    fs::remove_file(lock).unwrap();
    assert_eq!((watch.check(), watch.check()), (Some("1.12.0".into()), None));
}

fn random_snapshot(random: &mut Random) -> Value {
    let status = json!({
        "controllerConnected": random.chance(80), "controllerType": random.pick(&["dualsense", "dualsense-edge", "unknown"]),
        "batteryPercent": random.pick(&[json!(50), json!(100), json!(5), Value::Null]), "rawPowerState": random.below(17),
        "supportedHostPersonaModes": random.pick(&[json!(["dualsense"]), json!(["dualsense", "ds4", "xbox"]), json!([])]),
        "firmwareFlags": { "sleepControllerControl": random.chance(50) }, "firmwareVersion": random.pick(&["1.2.3", ""]), "hostPersonaMode": "ds4",
    });
    json!({
        "state": random.pick(&["connected", "connected", "connected", "no-bridge"]), "message": "Text of AA:BB:CC:DD:EE:FF",
        "status": if random.chance(90) { status } else { Value::Null },
        "batteryMinutesLeft": random.pick(&[json!(30), json!(200), Value::Null]),
        "personaTransition": random.pick(&[Value::Null, Value::Null, json!({})]),
        "diagnostics": { "protocolVersion": random.pick(&[json!("1.5"), Value::Null]), "lastError": random.pick(&[Value::Null, json!("in /home/ann/x")]) },
        "settings": {
            "controllerProfiles": [{ "id": "default", "name": "Default" }, { "id": "game:hades", "name": "Hades" }, { "id": "mine", "name": "Größe" }],
            "selectedControllerProfileId": random.pick(&["default", "game:hades", "mine", "gone"]),
            "hostPersonaMode": random.pick(&["dualsense", "ds4", "xbox"]), "duplexMicEnabled": random.chance(50), "micMuted": random.chance(50),
            "hapticsEnabled": random.chance(50), "hapticsGainPercent": 120, "hapticsBufferAuto": random.chance(50), "hapticsBufferLength": 64,
            "speakerEnabled": random.chance(50), "speakerVolumePercent": 80, "speakerBoostDb": 6, "adaptiveTriggersEnabled": random.chance(50),
            "pollingRateMode": "1000", "idleDisconnectEnabled": random.chance(50), "idleDisconnectTimeoutMinutes": 10,
        },
    })
}

#[test]
fn tray_menus() {
    let mut random = Random(72);
    let mut requests: Vec<_> = (0..1_500).map(|_| {
        json!({ "op": "tray", "snapshot": random_snapshot(&mut random), "vdsd": random.chance(50) })
    }).collect();
    requests.push(json!({ "op": "darken", "pixels": (0..4_000).map(|_| random.below(256)).collect::<Vec<_>>() }));
    fn plain_entry(entry: &Entry) -> Value {
        let (kind, checked) = match entry.mark {
            Mark::None if entry.label.is_empty() => (json!("separator"), None),
            Mark::None => (Value::Null, None),
            Mark::Radio(checked) => (json!("radio"), Some(checked)),
            Mark::Check(checked) => (json!("checkbox"), Some(checked)),
        };
        let action = entry.action.as_ref().map(|action| match action {
            Action::Open => json!(["Open", []]),
            Action::Quit => json!(["Quit", []]),
            Action::Bridge(name, args) => json!([name, args]),
        });
        json!([entry.label, entry.enabled, kind, checked, action, entry.children.iter().map(plain_entry).collect::<Vec<_>>()])
    }
    compare(&requests, &ask_original("tray", &requests), |request| {
        if request["op"] == "darken" {
            let mut pixels = bytes(&request["pixels"]);
            // The original leaves what is invisible anyway.
            let clear: Vec<_> = pixels.as_chunks::<4>().0.iter().map(|pixel| (pixel[3] == 0).then_some(*pixel)).collect();
            tray::darken(&mut pixels);
            for (pixel, clear) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(clear) {
                *pixel = clear.unwrap_or(*pixel);
            }
            return json!(pixels);
        }
        json!(tray::menu(&request["snapshot"], request["vdsd"] == true).iter().map(plain_entry).collect::<Vec<_>>())
    });

    // The battery icon: as large as asked for, and different for each number.
    let icons: BTreeSet<_> = (0..=100).map(|percent| tray::battery_icon(percent, false, false)).collect();
    assert_eq!((icons.len(), icons.first().unwrap().len()), (101, 32 * 32 * 4));
}

#[test]
fn support_reports() {
    let mut random = Random(73);
    let requests: Vec<_> = (0..500).map(|_| {
        let bluetooth = json!({
            "mode": random.pick(&["vds", "normal"]), "switching": false, "listening": random.chance(50), "auto": random.chance(50),
            "idleSeconds": 60, "lastError": "",
        });
        let vds = json!({
            "available": random.chance(80), "error": random.pick(&["", "refused"]), "bluetooth": random.pick(&[bluetooth, Value::Null]),
            "controllers": [{
                "address": "AA:BB:CC:00:11:22", "name": random.pick(&["", "Pad"]), "paired": true, "online": random.chance(50),
                "registered": random.chance(50), "connected": random.chance(50), "path": "", "profile": "", "ports": [],
            }],
        });
        let lines: Vec<_> = (0..random.below(100)).map(|line| format!("{line} aa_bb_cc_dd_ee_ff /home/ann/.config")).collect();
        let log = json!({ "available": random.chance(80), "error": random.pick(&["", "old"]), "traceInput": false, "traceOutput": false, "lines": lines });
        let text: String = (0..60).map(|_| random.pick(&["AA", "b", ":", ":", "0f:", "0f:", "1_", "-", "Ä", " ", "0a-", "11:22:33:44:55:66"])).collect();
        json!({ "op": "report", "text": text, "input": {
            "appVersion": "1.11.0", "electronVersion": "43", "platform": "linux", "arch": "x64", "osName": "Arch", "kernel": "7", "installType": "AppImage",
            "vdsdVersion": random.pick(&[json!("1.11.0"), Value::Null]), "driver": random.pick(&[json!("vhci_hcd"), Value::Null]),
            "snapshot": random_snapshot(&mut random), "vds": random.pick(&[vds, Value::Null]), "daemonLog": random.pick(&[log, Value::Null]),
            "homeDir": random.pick(&["/home/ann", "/"]), "now": 1_790_000_000_123_u64,
        } })
    }).collect();
    compare(&requests, &ask_original("reports-support", &requests), |request| {
        let input = &request["input"];
        let is = |value: &Value| *value == true;
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        let bluetooth = &input["vds"]["bluetooth"];
        let controller = &input["vds"]["controllers"][0];
        let vds = input["vds"].is_object().then(|| Status {
            available: is(&input["vds"]["available"]),
            error: text(&input["vds"]["error"]),
            access_hint: None,
            bluetooth: bluetooth.is_object().then(|| Bluetooth {
                mode: if bluetooth["mode"] == "normal" { BluetoothMode::Normal } else { BluetoothMode::Vds },
                switching: false, listening: is(&bluetooth["listening"]), auto: is(&bluetooth["auto"]), idle_seconds: 60.0, last_error: String::new(),
            }),
            controllers: vec![Controller {
                address: text(&controller["address"]), name: text(&controller["name"]), online: is(&controller["online"]),
                registered: is(&controller["registered"]), connected: is(&controller["connected"]), ..Controller::default()
            }],
        });
        let log = input["daemonLog"].is_object().then(|| DaemonLog {
            available: is(&input["daemonLog"]["available"]), error: text(&input["daemonLog"]["error"]),
            lines: serde_json::from_value(input["daemonLog"]["lines"].clone()).unwrap(), ..DaemonLog::default()
        });
        let report = support::Report {
            app_version: "1.11.0", webview: ("Electron", "43"), platform: "linux", arch: "x64", os_name: "Arch", kernel: "7", install_type: "AppImage",
            vdsd_version: input["vdsdVersion"].as_str(), driver: input["driver"].as_str(), snapshot: &input["snapshot"], vds: vds.as_ref(),
            daemon_log: log.as_ref(), home: input["homeDir"].as_str().unwrap(), now: input["now"].as_u64().unwrap(),
        };
        json!([report.text(), support::mask_addresses(request["text"].as_str().unwrap())])
    });
}

#[test]
fn sound_haptics() {
    let mut random = Random(74);
    let folder = Folder::new("haptics");
    let requests: Vec<_> = (0..40).map(|index| {
        let configs: Vec<_> = (0..1 + random.below(3)).map(|_| json!({
            "gainPercent": random.below(201), "bassFocus": random.pick(&["deep", "balanced", "punchy", "wide"]),
            "response": random.pick(&["subtle", "balanced", "strong"]), "attack": random.pick(&["soft", "balanced", "fast", "sharp"]),
            "release": random.pick(&["tight", "balanced", "smooth", "long"]),
        })).collect();
        let level = random.pick(&[0.001, 0.05, 0.5, 1.0]);
        let pitch = 20.0 + random.below(400) as f64;
        let samples: Vec<_> = (0..2_000).map(|index| {
            let noise = random.below(2_000) as f64 / 1_000.0 - 1.0;
            // As exact as the samples really are.
            let sample = (level * (0.8 * (f64::from(index / 2) * pitch / 7_639.0).sin() + 0.2 * noise)) as f32;
            f64::from(sample)
        }).collect();
        json!({
            "op": "haptics", "script": original_folder().join("native/audio-helper-linux.mjs"), "file": folder.0.join(format!("{index}.mjs")),
            "configs": configs, "samples": samples,
        })
    }).collect();
    let original = ask_original("haptics", &requests);
    for (request, original) in requests.iter().zip(&original) {
        let configs: Vec<_> = request["configs"].as_array().unwrap().iter().map(|config| {
            let choice = |key: &str| config[key].clone();
            AudioHaptics {
                source: serde_json::from_value(json!("system-audio")).unwrap(),
                gain_percent: config["gainPercent"].as_u64().unwrap() as u16,
                bass_focus: serde_json::from_value(choice("bassFocus")).unwrap(),
                response: serde_json::from_value(choice("response")).unwrap(),
                attack: serde_json::from_value(choice("attack")).unwrap(),
                release: serde_json::from_value(choice("release")).unwrap(),
                persona: p::HostPersonaMode::DualSense,
            }
        }).collect();
        let samples: Vec<f32> = serde_json::from_value(request["samples"].clone()).unwrap();
        let mut processor = linux_audio::Processor::new(&configs[0]);
        let mut output = Vec::new();
        for (index, config) in configs.iter().enumerate() {
            if index > 0 {
                processor.configure(config);
            }
            output.extend(samples.as_chunks::<2>().0.iter().flat_map(|frame| processor.frame(*frame)));
        }
        let test: Vec<_> = sound::test_haptics(configs[0].gain_percent).into_iter().flatten().skip(2).step_by(1_201).collect();
        for (ours, original) in [(output, &original[0]), (test, &original[1])] {
            let original: Vec<f32> = serde_json::from_value(original.clone()).unwrap();
            assert_eq!(ours.len(), original.len());
            for (index, (ours, original)) in ours.iter().zip(&original).enumerate() {
                assert!((ours - original).abs() < 1e-5, "sample {index}: ours {ours}, original {original}, {:?}", configs);
            }
        }
    }
}

#[test]
fn pipewire_objects() {
    let node = |id: u64, class: &str, props: Value| {
        let mut props = props;
        props["media.class"] = class.into();
        json!({ "id": id, "type": "PipeWire:Interface:Node", "info": { "state": "running", "props": props } })
    };
    let objects = json!([
        { "id": 1, "type": "PipeWire:Interface:Core" },
        node(2, "Audio/Sink", json!({ "node.name": "alsa_output.pci", "node.description": "Speakers" })),
        node(3, "Audio/Sink", json!({ "node.name": "loopback", "node.description": "DualSense filter" })),
        node(4, "Audio/Sink", json!({ "node.name": "alsa_output.usb-Sony_DualSense" })),
        node(5, "Stream/Output/Audio", json!({ "application.process.id": 77, "application.name": "Game", "application.process.binary": "game" })),
        node(6, "Stream/Output/Audio", json!({ "application.process.id": "77", "application.name": "Game" })),
        node(7, "Stream/Output/Audio", json!({ "application.process.id": "78", "node.name": "music" })),
        node(8, "Stream/Output/Audio", json!({ "node.name": "nobody" })),
    ]);
    let sessions = json!(linux_audio::find_sessions(&objects));
    let names: Vec<_> = sessions.as_array().unwrap().iter()
        .map(|session| json!([session["processId"], session["displayName"], session["state"], session["endpointName"]])).collect();
    assert_eq!(json!(names), json!([
        [77, "Game", "active", "alsa_output.usb-Sony_DualSense"], [78, "music", "active", "alsa_output.usb-Sony_DualSense"],
    ]));
    assert!(linux_audio::find_output(&json!([])).is_none());
    assert!(linux_audio::is_mic("alsa_input.usb-Sony_DualSense") && !linux_audio::is_mic("alsa_output.usb-Sony_DualSense.monitor"));
}
