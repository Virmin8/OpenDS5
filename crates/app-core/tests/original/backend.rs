// SPDX-License-Identifier: AGPL-3.0-only
//! The parts that run beside the interface: files, games and triggers.

use super::*;
use app_core::battery::{BatteryEstimator, Learned};
use app_core::game_settings::{GameSettings, Selections, Service};
use app_core::game_watcher::GameWatcher;
use app_core::processes::{Process, candidates};
use app_core::profile_store::ProfileStore;
use app_core::signal::SignalWatch;
use app_core::trigger_engine::{Sink, Trigger, TriggerEngine};
use app_core::trigger_profiles::{Effect, EngineStatus, MatchedBy, Source};
use app_core::window_state::{self, Rect};
use app_core::{backup, library};
use std::cell::Cell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// A folder in memory-backed temporary storage, removed afterwards.
pub(super) struct Folder(pub(super) PathBuf);

impl Folder {
    pub(super) fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("opends5-{name}-{}", std::process::id()));
        let folder = Self(path);
        folder.fill(&Value::Null);
        folder
    }

    /// Replaces everything by these files.
    fn fill(&self, files: &Value) {
        let _ = std::fs::remove_dir_all(&self.0);
        std::fs::create_dir_all(&self.0).unwrap();
        for (name, text) in files.as_object().into_iter().flatten() {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text.as_str().unwrap()).unwrap();
        }
    }

    fn files(&self) -> Map<String, Value> {
        fn walk(folder: &Path, prefix: &str, files: &mut Map<String, Value>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let entry = entry.unwrap();
                let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
                if entry.path().is_dir() {
                    walk(&entry.path(), &format!("{name}/"), files);
                } else {
                    let text = std::fs::read(entry.path()).unwrap();
                    files.insert(name, String::from_utf8_lossy(&text).into());
                }
            }
        }
        let mut files = Map::new();
        walk(&self.0, "", &mut files);
        files
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn numbers<const N: usize>(value: &Value) -> [f64; N] {
    std::array::from_fn(|index| value[index].as_f64().unwrap())
}

#[test]
fn small_parts() {
    let mut random = Random(50);
    let mut requests = Vec::new();
    for _ in 0..3_000 {
        let mut now = 1_000_000;
        let mut level = 100;
        let readings: Vec<_> = (0..random.below(60)).map(|_| {
            now += random.pick(&[1_000, 60_000, 700_000, 1_800_000, 20_000_000]);
            level = match random.below(8) {
                0 => 100,
                1..4 => level,
                _ => (level - 10 * (1 + random.below(5) / 4) as i32).max(0),
            };
            json!([if random.chance(5) { Value::Null } else { json!(level) }, now])
        }).collect();
        let learned = random.pick(&[json!({ "minutesPerStep": null, "steps": 0 }), json!({ "minutesPerStep": 41.5, "steps": 7 })]);
        requests.push(json!({ "op": "battery", "learned": learned, "readings": readings }));
        let mut now = 1_000_000;
        let mut weak = false;
        let readings: Vec<_> = (0..random.below(200)).map(|_| {
            now += random.pick(&[1_000, 20_000, 60_000]);
            weak ^= random.chance(15);
            let dbm = if weak { json!(-23) } else { json!(-22) };
            json!([if random.chance(3) { Value::Null } else { dbm }, now])
        }).collect();
        requests.push(json!({ "op": "signal", "readings": readings }));
        let mut side = |low: i32, high: i32| low + random.below((high - low) as usize) as i32;
        requests.push(json!({
            "op": "window",
            "rect": [f64::from(side(-6_000, 6_000)) / 2.0, side(-3_000, 3_000), side(1, 4_000), side(1, 3_000)],
            "area": [side(-3_000, 3_000), side(-500, 500), side(300, 4_000), side(300, 2_500)],
            "minimum": [side(200, 1_300), side(200, 900)], "scale": side(50, 201),
        }));
        let windows = random.chance(50);
        let names = ["Game.exe", "steam.exe", "bash", "systemd-x", "vkcube", "EasyAntiCheat_x64.exe", "wine64", "chrome.exe", "Größe.exe", "a b", "", "BEService.exe", "pipewire", "code.exe"];
        let paths = [
            "/usr/bin/x", "/home/u/.steam/steamapps/common/G/g", "/opt/Heroic/x", "",
            r"C:\Windows\System32\x.exe", r"D:\SteamLibrary\steamapps\common\G\g.exe", r"C:\Program Files\X\x.exe",
            r"C:\Program Files\Microsoft\x.exe", r"E:\Games\x.exe",
        ];
        let processes: Vec<_> = (0..random.pick(&[3, 6, 45])).map(|i| {
            let numbered = format!("tool{}", i * 7 % 45);
            let mut name = if random.chance(60) { numbered.as_str() } else { random.pick(&names) }.to_owned();
            if windows && !name.ends_with(".exe") {
                name += ".exe";
            }
            let started = if random.chance(70) { json!(name.to_lowercase()) } else { Value::Null };
            // Mostly without games, to see the other programs too.
            let path = if random.chance(80) { random.pick(&["/usr/bin/x", r"C:\Program Files\X\x.exe"]) } else { random.pick(&paths) };
            json!([name, started, if random.chance(10) { Value::Null } else { json!(path) }])
        }).collect();
        requests.push(json!({ "op": "candidates", "processes": processes, "windows": windows }));
    }
    let original = ask_original("small-parts", &requests);
    compare(&requests, &original, |request| {
        let readings = request["readings"].as_array().into_iter().flatten()
            .map(|reading| (reading[0].as_i64(), reading[1].as_u64().unwrap()));
        plain(match request["op"].as_str().unwrap() {
            "battery" => {
                let learned: Learned = serde_json::from_value(request["learned"].clone()).unwrap();
                let mut estimator = BatteryEstimator::new(learned);
                readings.map(|(level, now)| {
                    let level = level.map(|level| level as u8);
                    json!([estimator.update(level, now), estimator.minutes_left(level, now), estimator.learned()])
                }).collect()
            }
            "signal" => {
                let mut watch = SignalWatch::default();
                readings.map(|(dbm, now)| watch.update(dbm.map(|dbm| dbm as i8), now)).collect()
            }
            "window" => {
                let rect = |key: &str| {
                    let [x, y, width, height] = numbers(&request[key]);
                    Rect { x, y, width, height }
                };
                let (bounds, area) = (rect("rect"), rect("area"));
                let minimum = numbers::<2>(&request["minimum"]).into();
                let fit = bounds.touches(&area).then(|| {
                    let rect = bounds.fit(area, minimum);
                    [rect.x, rect.y, rect.width, rect.height]
                });
                let scale = request["scale"].as_f64().unwrap();
                json!([fit, window_state::default_size(scale, (area.width, area.height), minimum)])
            }
            _ => {
                let processes: Vec<_> = request["processes"].as_array().unwrap().iter().map(|process| {
                    let text = |index: usize| process[index].as_str().map(str::to_owned);
                    Process { name: text(0).unwrap(), started_as: text(1), path: text(2) }
                }).collect();
                json!(candidates(&processes, request["windows"] == true))
            }
        })
    });
}

#[test]
fn backups() {
    let mut random = Random(51);
    let mut requests = Vec::new();
    for _ in 0..400 {
        let names = ["trigger-profiles/a.json", "trigger-profiles/b c.json", "trigger-profiles/engine-state.json",
            "game-artwork/1.png", "game-artwork/.hidden", "game-artwork/sub/x.png", "window-state.json"];
        let settings = |random: &mut Random| {
            let mut settings = json!({ "a": random.below(9) });
            for key in ["setupSkipped", "launchAtStartupEnabled", "installedModuleSourceHash"] {
                if random.chance(50) {
                    settings[key] = json!(random.below(9));
                }
            }
            settings
        };
        let mut before = Map::new();
        for name in names {
            if random.chance(50) {
                before.insert(name.into(), format!("old {name}").into());
            }
        }
        if random.chance(85) {
            before.insert("settings.json".into(), settings(&mut random).to_string().into());
        }
        let mut files = Map::new();
        for name in names {
            if random.chance(if name.starts_with("trigger-profiles") || name.ends_with("1.png") { 50 } else { 4 }) {
                files.insert(name.into(), random.pick(&["bmV3", "bmV3IQ==", ""]).into());
            }
        }
        let mut backup = json!({ "format": "opends5-backup", "version": 1, "settings": settings(&mut random), "files": files });
        match random.below(16) {
            0 => backup["format"] = json!("x"),
            1 => backup["version"] = json!(2),
            2 => backup["version"] = json!("1"),
            3 => backup["settings"] = json!([]),
            4 => backup["files"] = json!(null),
            5 => backup["files"]["../x"] = json!("bmV3"),
            6 => backup["files"]["game-artwork/x"] = json!(5),
            7 => backup = json!(null),
            _ => {}
        }
        requests.push(json!({ "op": "backup", "backup": backup, "before": before }));
    }
    let original = ask_original("backups", &requests);
    let folder = Folder::new("backups");
    compare(&requests, &original, |request| {
        folder.fill(&request["before"]);
        let created = backup::create(&folder.0, "1.2.3", 1_790_000_000_123).unwrap();
        // A backup can be read again.
        assert!(backup::parse(&created).is_ok());
        let created: Value = serde_json::from_str(&created).unwrap();
        match backup::parse(&request["backup"].to_string()) {
            Err(error) => json!([created, error.to_string(), null]),
            Ok(parsed) => {
                backup::stage(&folder.0, &parsed).unwrap();
                assert!(backup::apply_staged(&folder.0).unwrap());
                assert!(!backup::apply_staged(&folder.0).unwrap());
                json!([created, null, folder.files()])
            }
        }
    });
}

#[test]
fn profile_files() {
    let mut random = Random(52);
    let mut requests = Vec::new();
    let names = ["Game", "game", "Élan", "elan", "Zebra", "a-b", "a b", "10", "9", "ß", "日本", "_x", "Game (2)"];
    let ids = ["default", "game", "a/b", "😀", "x", "élan"];
    let profile = |random: &mut Random| {
        let mut profile = random_profile(random);
        profile["name"] = json!(random.pick(&names));
        profile["id"] = json!(random.pick(&ids));
        if random.chance(10) {
            damage(random, &mut profile);
        }
        if profile.is_object() { profile } else { json!({}) }
    };
    for _ in 0..300 {
        let mut files = Map::new();
        for _ in 0..random.below(8) {
            let name = random.pick(&["a.json", "b.json", "B.json", "c.txt", "d.json", "é.json"]);
            let text = if random.chance(5) { "{".into() } else { profile(&mut random).to_string() };
            files.insert(name.into(), text.into());
        }
        let state = random.pick(&["{\"enabled\":true,\"pinnedProfileId\":\"x\"}", "{\"enabled\":1,\"pinnedProfileId\":2}", "7", ""]);
        files.insert("engine-state.json".into(), state.into());
        let steps: Vec<_> = (0..6).map(|_| match random.below(5) {
            0 => json!(["save", profile(&mut random)]),
            1 => json!(["importProfile", profile(&mut random), "import"]),
            2 => json!(["importProfile", profile(&mut random), "library", "lib.json"]),
            3 => json!(["resetToLibrary", random.pick(&ids), profile(&mut random)]),
            _ => json!(["delete", random.pick(&ids)]),
        }).collect();
        requests.push(json!({ "op": "store", "files": files, "steps": steps }));
        let entry = |random: &mut Random| {
            let mut entry = json!({ "file": "x-1.json", "name": "n", "game": "g", "author": "a", "description": "d",
                "capabilities": "c", "tier": "verified", "origin": { "kind": "port", "from": "m" } });
            if random.chance(50) {
                damage(random, &mut entry);
            }
            entry
        };
        let replies: Vec<_> = (0..3).map(|_| {
            let index: Vec<_> = (0..4).map(|_| entry(&mut random)).collect();
            let native = random.pick(&[
                json!([{ "game": "a", "features": { "triggers": true, "haptics": 1 } }, { "game": "" }, 5, { "game": "b", "features": null }]),
                json!({}),
            ]);
            let index = random.pick(&[json!(index).to_string(), json!(index).to_string(), "{}".into(), "[".into()]);
            json!([random.chance(75).then_some(index), random.chance(75).then_some(native.to_string())])
        }).collect();
        requests.push(json!({ "op": "library", "replies": replies }));
    }
    let original = ask_original("profile-files", &requests);
    let folder = Folder::new("profile-files");
    compare(&requests, &original, |request| {
        if request["op"] == "library" {
            folder.fill(&Value::Null);
            return request["replies"].as_array().unwrap().iter().map(|reply| {
                let fetch = |url: &str, _: usize| {
                    let text = &reply[usize::from(url.ends_with("native.json"))];
                    text.as_str().map(str::to_owned).ok_or("status 404".into())
                };
                let mut catalog = json!(library::catalog(&folder.0, &fetch, 1));
                let failed = catalog.as_object_mut().unwrap().shift_remove("error").is_some();
                json!([catalog, failed])
            }).collect();
        }
        folder.fill(&request["files"]);
        let store = ProfileStore::open(folder.0.clone()).unwrap();
        let steps: Vec<_> = request["steps"].as_array().unwrap().iter().enumerate().map(|(i, step)| {
            let now = 1_000 + i as u64;
            let id = step[1].as_str().unwrap_or_default();
            let imported = |result: app_core::Result<TriggerProfile>| match result {
                Ok(profile) => json!({ "ok": { "ok": true, "profile": profile } }),
                Err(error) => json!({ "ok": { "ok": false, "error": error.to_string() } }),
            };
            let result = match step[0].as_str().unwrap() {
                "save" => match store.save(step[1].clone(), now) {
                    Ok(profile) => json!({ "ok": profile }),
                    Err(error) => json!({ "error": error.to_string() }),
                },
                "importProfile" => {
                    let source = if step[2] == "import" { Source::Import } else { Source::Library };
                    imported(store.import(&step[1], source, step[3].as_str(), now))
                }
                "resetToLibrary" => imported(store.reset_to_library(id, &step[2], now)),
                _ => json!({ "ok": store.delete(id).unwrap() }),
            };
            json!([result, store.list()])
        }).collect();
        let mut names: Vec<_> = folder.files().into_iter().map(|(name, _)| name).collect();
        names.sort();
        plain(json!([store.load_engine_state(), steps, names]))
    });
}

#[derive(Default)]
struct Controller {
    calls: Vec<Value>,
    failing: bool,
}

impl Controller {
    fn call(&mut self, call: Value) -> app_core::Result<()> {
        if self.failing {
            return Err("no controller".into());
        }
        self.calls.push(call);
        Ok(())
    }
}

impl Sink for Controller {
    fn apply(&mut self, effect: &Effect, trigger: Trigger) -> app_core::Result<()> {
        self.call(json!([trigger, effect]))
    }
    fn reset(&mut self) -> app_core::Result<()> {
        self.call("reset".into())
    }
}

#[test]
fn triggers() {
    let mut random = Random(53);
    let games = ["one", "two", "three"];
    let game = |random: &mut Random, id: &str| {
        let mut profile = random_profile(random);
        profile["id"] = id.into();
        profile["name"] = id.into();
        profile["match"]["processNames"] = json!([format!("{id}.EXE"), "shared"]);
        profile
    };
    let mut requests = Vec::new();
    for _ in 0..500 {
        let profiles: Vec<_> = games.iter().map(|id| game(&mut random, id)).collect();
        let mut now = 5_000.0;
        let mut input = json!({ "l2": 0, "r2": 0, "lx": 128, "ly": 128, "buttons": [] });
        let mut steps = vec![json!(["setEnabled", true])];
        for _ in 0..80 {
            let fail = random.chance(6);
            steps.push(match random.below(60) {
                0 => json!(["setEnabled", random.chance(70), fail]),
                1 => json!(["suspend", null, fail]),
                2..4 => json!(["resume", null, fail]),
                4..6 => {
                    let slots = random_slots(&mut random);
                    json!(["setDraftPreview", { "l2": slots["l2"], "r2": null }, fail])
                },
                6..8 => json!(["setDraftPreview", null, fail]),
                8 => json!(["pinProfile", random.pick(&[json!(null), json!(null), json!("two"), json!("gone")])]),
                9 => {
                    let id = random.pick(&games);
                    json!(["profile", game(&mut random, id)])
                },
                10 => json!(["delete", random.pick(&games)]),
                11..14 => json!(["selectState", format!("state {}", random.below(5)), fail]),
                14..18 => json!(["running", (0..random.below(3)).map(|_| random.pick(&["one.exe", "two.exe", "three.exe", "shared"])).collect::<Vec<_>>()]),
                18..28 => json!(["tick", random.pick(&[100, 2_000, 2_000, 5_000])]),
                _ => {
                    now += random.pick(&[4.0, 4.0, 40.0, 300.0]);
                    input["timestampMs"] = json!(now);
                    match random.below(4) {
                        0 => input["l2"] = json!(random.pick(&[0, 100, 200, 255])),
                        1 => input["r2"] = json!(random.pick(&[0, 100, 200, 255])),
                        2 => input["lx"] = json!(random.below(256)),
                        _ => {
                            let mut buttons: Vec<_> = KNOWN_BUTTONS.into_iter().filter(|_| random.chance(15)).collect();
                            buttons.sort();
                            input["buttons"] = json!(buttons);
                        }
                    }
                    json!(["input", input])
                }
            });
        }
        requests.push(json!({ "op": "engine", "profiles": profiles, "steps": steps }));
    }
    let original = ask_original("triggers", &requests);
    let folder = Folder::new("triggers");
    let written = Cell::new(0);
    compare(&requests, &original, |request| {
        let files = request["profiles"].as_array().unwrap().iter()
            .map(|profile| (format!("{}.json", profile["id"].as_str().unwrap()), profile.to_string().into()));
        folder.fill(&Value::Object(files.collect()));
        let store = ProfileStore::open(folder.0.clone()).unwrap();
        let running = Arc::new(Mutex::new(HashSet::new()));
        let programs = running.clone();
        let mut engine = TriggerEngine::new(store, GameWatcher::new(move || programs.lock().unwrap().clone()));
        let mut now = 1_000_000;
        let sink = &mut Controller::default();
        request["steps"].as_array().unwrap().iter().map(|step| {
            let arg = &step[1];
            let text = arg.as_str().map(str::to_owned);
            sink.failing = step[2] == true;
            let result = match step[0].as_str().unwrap() {
                "setEnabled" => engine.set_enabled(arg == true, now, sink),
                "suspend" => engine.suspend(sink),
                "resume" => engine.resume(sink),
                "setDraftPreview" => engine.set_draft(serde_json::from_value(arg.clone()).unwrap(), sink),
                "pinProfile" => engine.pin(text, sink),
                "selectState" => engine.select_state(&text.unwrap(), sink),
                "profile" => {
                    let path = folder.0.join(format!("{}.json", arg["id"].as_str().unwrap()));
                    std::fs::write(path, arg.to_string()).unwrap();
                    engine.refresh_profiles(sink)
                }
                "delete" => {
                    engine.store.delete(&text.unwrap()).unwrap();
                    engine.refresh_profiles(sink)
                }
                "running" => {
                    *running.lock().unwrap() = serde_json::from_value(arg.clone()).unwrap();
                    Ok(())
                }
                "tick" => {
                    now += arg.as_u64().unwrap();
                    engine.tick(now, sink)
                }
                _ => {
                    now += 4;
                    let input = input_state(arg);
                    sink.calls.extend(engine.input(&input, now).map(|sample| json!(sample)));
                    engine.flush(sink)
                }
            };
            let calls = std::mem::take(&mut sink.calls);
            written.set(written.get() + calls.len());
            json!([calls, engine.status(), result.is_err()])
        }).collect()
    });
    assert!(written.get() > 5_000, "{}", written.get());
}

struct Profiles {
    selections: Selections,
    linked: Map<String, Value>,
    owned: Vec<String>,
    calls: Vec<Value>,
    failing: bool,
}

impl Profiles {
    fn select(&mut self, key: &str, id: &str) -> app_core::Result<()> {
        if self.failing {
            return Err("no controller".into());
        }
        self.calls.push(json!([key, id]));
        self.pick(key, id);
        Ok(())
    }

    fn pick(&mut self, key: &str, id: &str) {
        match key {
            "controllerProfileId" => self.selections.controller_profile_id = id.into(),
            _ => self.selections.button_remapping_profile_id = id.into(),
        }
    }
}

impl Service for Profiles {
    fn selections(&self) -> Selections {
        self.selections.clone()
    }
    fn has_game_settings(&self, id: &str) -> bool {
        self.owned.iter().any(|owned| owned == id)
    }
    fn linked_profile(&self, id: &str) -> Option<String> {
        self.linked.get(id)?.as_str().map(str::to_owned)
    }
    fn ensure_game_settings(&mut self, id: &str, name: &str) -> app_core::Result<()> {
        self.calls.push(json!(["ensure", id, name]));
        self.owned.push(id.into());
        Ok(())
    }
    fn select_controller_profile(&mut self, id: &str) -> app_core::Result<()> {
        self.select("controllerProfileId", id)
    }
    fn select_remapping_profile(&mut self, id: &str) -> app_core::Result<()> {
        self.select("buttonRemappingProfileId", id)
    }
}

#[test]
fn game_settings() {
    let mut random = Random(54);
    let games = ["default", "one", "two", "three"];
    let profiles = ["default", "mine", "other", "game:one", "game:gone"];
    let keys = ["controllerProfileId", "buttonRemappingProfileId"];
    let mut requests = Vec::new();
    for _ in 0..1_500 {
        let mut selections = || json!({ keys[0]: random.pick(&profiles), keys[1]: random.pick(&profiles) });
        let (saved, selections) = (json!({ "restore": selections() }).to_string(), selections());
        let steps: Vec<_> = (0..25).map(|i| {
            let game = random.pick(&games[1..]);
            let status = EngineStatus {
                enabled: random.chance(85),
                suspended: random.chance(20),
                active_profile_id: random.pick(&games).into(),
                matched_by: MatchedBy::Process,
                matched_name: None,
                active_state_name: None,
            };
            let (step, args) = match random.below(9) {
                _ if i == 0 => ("recover", json!([])),
                0 => ("enterEditScope", json!([game, "Name"])),
                1 => ("exitEditScope", json!([])),
                2 => ("onProfileDeleted", json!([game])),
                3 => ("refresh", json!([])),
                4 => ("link", json!([game, random.pick(&[json!(null), json!("mine"), json!("other")])])),
                5 => ("select", json!([random.pick(&keys), random.pick(&profiles)])),
                _ => ("onEngineStatus", json!([status])),
            };
            json!([step, args, random.chance(4)])
        }).collect();
        requests.push(json!({
            "op": "games", "saved": random.pick(&[saved, "{}".into(), "[".into(), "{\"restore\":null}".into()]),
            "linked": { "two": "mine" }, "owned": ["one"], "selections": selections, "steps": steps,
        }));
    }
    let original = ask_original("game-settings", &requests);
    let folder = Folder::new("game-settings");
    let path = folder.0.join("game-settings-state.json");
    compare(&requests, &original, |request| {
        std::fs::write(&path, request["saved"].as_str().unwrap()).unwrap();
        let mut service = Profiles {
            selections: serde_json::from_value(request["selections"].clone()).unwrap(),
            linked: request["linked"].as_object().unwrap().clone(),
            owned: vec!["one".into()],
            calls: vec![],
            failing: false,
        };
        let mut games = GameSettings::open(&folder.0);
        let steps = request["steps"].as_array().unwrap().iter();
        // Only a change writes the file; until then it may be damaged.
        steps.map(|step| {
            let text = |index: usize| step[1][index].as_str().unwrap();
            service.failing = step[2] == true;
            match step[0].as_str().unwrap() {
                "recover" => drop(games.recover(&mut service)),
                "enterEditScope" => games.edit(text(0), text(1)),
                "exitEditScope" => games.stop_editing(),
                "onProfileDeleted" => games.profile_deleted(text(0)),
                "refresh" => games.refresh(),
                "link" => {
                    service.linked.insert(text(0).into(), step[1][1].clone());
                    games.refresh();
                }
                "select" => service.pick(text(0), text(1)),
                _ => games.follow(&serde_json::from_value(step[1][0].clone()).unwrap()),
            }
            let _ = games.settle(&mut service);
            json!([std::mem::take(&mut service.calls), games.status(), read_or_null(&path)])
        }).collect()
    });
}

fn read_or_null(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap_or_default()
}
