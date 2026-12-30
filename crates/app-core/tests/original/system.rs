// SPDX-License-Identifier: AGPL-3.0-only
//! What the app does to the computer around it.

use super::backend::Folder;
use super::*;
use app_core::artwork::{Artwork, Game};
use app_core::bridge::Transport;
use app_core::http::Reply;
use app_core::input_reader::{Decoder, find_node};
use app_core::installed_games::{self, Roots};
use app_core::pairing::{Dialog, Outcome, Stage, Steps, pair_new};
use app_core::vds::{Bluetooth, BluetoothMode, Status, TraceScope, Vds, VdsTransport, group_hint};
use app_core::{artwork, audio_blocks, steam_input};
use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn error_text(error: app_core::Error) -> Value {
    let text = if error.is::<serde_json::Error>() { "syntax".into() } else { error.to_string() };
    json!({ "error": text })
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(|item| item.as_str().unwrap()).collect()
}

#[test]
fn pairing_dialog() {
    let mut random = Random(61);
    let devices = ["AA:BB:CC:00:11:22", "aa:bb:cc:00:11:33", "12:34:56:78:9A:BC"];
    let lines = [
        "[NEW] Device {} DualSense Wireless Controller", "[NEW] Device {} Wireless Controller", "[NEW] Device {} Some TV",
        "[CHG] Device {} RSSI: -60", "[CHG] Device {} Name: DualSense Edge", "[CHG] Device {} Name:  ",
        "Device {} Wireless Controller", "Device {} Keyboard", "Device {}", "[DEL] Device {} Wireless Controller",
        "[CHG] Device {} Connected: yes", "Device has been removed", "[DualSense]# Pairing successful",
        "Pairing successful", "Failed to pair: org.bluez.Error.AuthenticationFailed", "Failed to pair: org.bluez.Error.AlreadyExists",
        "Device {} not available", "[CHG] Device {} Trusted: yes", "Changing {} trust succeeded", "trust succeeded",
        "\u{1b}[0;94m[bluetooth]\u{1b}[0m# [NEW] Device {} Wireless Controller\r", "[bluetooth]> ", "", "Agent registered",
        "\u{1}\u{1b}[K\u{2}[\u{1b}[0;93mCHG\u{1b}[0m] Device {} RSSI: 0xffffffc4 (-60)", "[NEW] Device {} Größe Wireless Controller",
        "No default controller available", "[bluetooth]# org.bluez.Error.NotReady",
    ];
    let requests: Vec<_> = (0..4_000).map(|_| {
        let count = 1 + random.below(14);
        let limit = if random.chance(80) { lines.len() - 2 } else { lines.len() };
        let device = random.pick(&devices);
        let text: String = (0..count).map(|_| {
            let device = if random.chance(80) { device } else { random.pick(&devices) };
            let device = if random.chance(50) { device.to_uppercase() } else { device.to_owned() };
            format!("{}\n", lines[random.below(limit)].replace("{}", &device))
        }).collect();
        let mut chunks = Vec::new();
        let mut rest = text.as_bytes();
        while !rest.is_empty() {
            let (chunk, later) = rest.split_at((1 + random.below(60)).min(rest.len()));
            // The original does not put halves of a letter or an escape together.
            let whole = std::str::from_utf8(chunk).is_ok_and(|chunk| {
                chunk.rsplit_once('\u{1b}').is_none_or(|(_, escape)| escape.contains(char::is_alphabetic))
            });
            let (chunk, later) = if whole { (chunk, later) } else { (rest, &[][..]) };
            chunks.push(chunk.to_vec());
            rest = later;
        }
        json!({ "op": "dialog", "chunks": chunks })
    }).collect();
    let original = ask_original("dialog", &requests);
    let count = |stage: &str| original.iter().filter(|answer| strings(&answer[1]).contains(&stage)).count();
    assert!(count("trusting") > 100, "{}", count("trusting"));
    assert!(original.iter().filter(|answer| answer[2]["ok"] == true).count() > 20);
    compare(&requests, &original, |request| {
        let mut dialog = Dialog::new();
        let mut written = dialog.take_commands();
        let mut stages = vec![Stage::Starting, dialog.stage()];
        let mut outcome = None;
        for chunk in request["chunks"].as_array().unwrap() {
            // Byte by byte, so that no stage goes unseen.
            for byte in bytes(chunk) {
                dialog.read(&[byte]);
                written += &dialog.take_commands();
                if stages.last() != Some(&dialog.stage()) {
                    stages.push(dialog.stage());
                }
            }
            outcome = dialog.take_outcome();
            if outcome.is_some() {
                written += "scan off\nquit\n";
                break;
            }
        }
        json!([written, stages, outcome])
    });
}

struct Script {
    before: Option<Bluetooth>,
    switching: i64,
    ready: Vec<Option<bool>>,
    outcome: Outcome,
    fail: String,
    steps: Vec<Value>,
}

impl Script {
    fn step(&mut self, name: &str, step: &str) -> app_core::Result<Status> {
        self.steps.push(step.into());
        if self.fail == name { Err("refused".into()) } else { Ok(Status::default()) }
    }
}

impl Steps for Script {
    fn status(&mut self) -> Status {
        self.steps.push("status".into());
        let mut bluetooth = self.before.clone();
        if let Some(bluetooth) = &mut bluetooth {
            bluetooth.switching = self.switching > 0;
        }
        self.switching -= 1;
        Status { bluetooth, ..Status::default() }
    }

    fn set_mode(&mut self, mode: BluetoothMode) -> app_core::Result<Status> {
        let mode = json!(mode);
        self.step(mode.as_str().unwrap(), mode.as_str().unwrap())
    }

    fn adapter_ready(&mut self) -> Option<bool> {
        self.steps.push("ready".into());
        if self.ready.len() > 1 { self.ready.remove(0) } else { self.ready[0] }
    }

    fn pair(&mut self) -> Outcome {
        self.steps.push("pair".into());
        self.outcome.clone()
    }

    fn attach(&mut self, address: &str) -> app_core::Result<Status> {
        self.step("attach", address)
    }

    fn progress(&mut self, stage: Stage) {
        self.steps.push(format!("stage {}", json!(stage).as_str().unwrap()).into());
    }

    fn sleep(&mut self, time: Duration) {
        self.steps.push(json!(time.as_millis() as u64));
    }
}

#[test]
fn pairing_flow() {
    let mut random = Random(62);
    let requests: Vec<_> = (0..1_000).map(|_| {
        let ready: Vec<_> = (0..1 + random.below(40)).map(|_| {
            if random.chance(80) { json!(false) } else { random.pick(&[json!(true), Value::Null]) }
        }).collect();
        json!({
            "op": "flow",
            "before": random.pick(&[Value::Null, json!({ "mode": "vds" }), json!({ "mode": "vds" }), json!({ "mode": "normal" })]),
            // The original asks once more after giving up, at 40.
            "switching": random.below(39), "ready": ready,
            "outcome": random.pick(&[
                json!({ "ok": true, "address": "A", "name": "N" }),
                json!({ "ok": false, "cancelled": true, "error": "Cancelled." }),
                json!({ "ok": false, "cancelled": false, "error": "No." }),
            ]),
            "fail": random.pick(&["", "", "", "normal", "vds", "attach"]),
        })
    }).collect();
    let original = ask_original("flow", &requests);
    compare(&requests, &original, |request| {
        let mode = match request["before"]["mode"].as_str() {
            Some("vds") => Some(BluetoothMode::Vds),
            Some(_) => Some(BluetoothMode::Normal),
            None => None,
        };
        let outcome = &request["outcome"];
        let mut script = Script {
            before: mode.map(|mode| Bluetooth {
                mode, switching: false, listening: true, auto: false, idle_seconds: 1.0, last_error: String::new(),
            }),
            switching: request["switching"].as_i64().unwrap(),
            ready: request["ready"].as_array().unwrap().iter().map(Value::as_bool).collect(),
            outcome: match (outcome["ok"] == true, outcome["cancelled"] == true) {
                (true, _) => Outcome::Paired { address: "A".into(), name: "N".into() },
                (_, true) => Outcome::Cancelled,
                _ => Outcome::Failed("No.".into()),
            },
            fail: request["fail"].as_str().unwrap().into(),
            steps: vec![],
        };
        let result = pair_new(&mut script);
        let result = result.map_or_else(|error| json!(error.to_string()), |(outcome, _)| json!(outcome));
        json!([script.steps, result])
    });
}

#[test]
fn input_events() {
    let mut random = Random(63);
    let requests: Vec<_> = (0..500).map(|_| {
        let mut stream = Vec::new();
        for _ in 0..random.below(80) {
            let (kind, code, value) = match random.below(5) {
                0 => (3, random.pick(&[0, 1, 2, 3, 4, 5]), random.below(256) as i32),
                1 => (3, random.pick(&[16, 17]), random.below(3) as i32 - 1),
                2 => (1, 0x130 + random.below(16) as u16, random.below(3) as i32),
                3 => (4, 4, 7),
                _ => (0, 0, 0),
            };
            stream.extend((0..16).map(|_| random.below(256) as u8));
            stream.extend(u16::to_le_bytes(kind));
            stream.extend(u16::to_le_bytes(code));
            stream.extend(i32::to_le_bytes(value));
        }
        let size = 1 + random.below(200);
        json!({ "op": "input", "chunks": stream.chunks(size).collect::<Vec<_>>() })
    }).collect();
    let original = ask_original("input", &requests);
    compare(&requests, &original, |request| {
        let mut decoder = Decoder::default();
        let mut states = Vec::new();
        for chunk in request["chunks"].as_array().unwrap() {
            decoder.feed(&bytes(chunk), 0.0, |s| states.push(json!([s.l2, s.r2, s.lx, s.ly, s.buttons])));
        }
        json!(states)
    });
}

#[test]
fn input_nodes() {
    let mut random = Random(64);
    let folder = Folder::new("nodes");
    let requests: Vec<_> = (0..200).map(|index| {
        let root = folder.0.join(index.to_string());
        fs::create_dir_all(&root).unwrap();
        for _ in 0..random.below(8) {
            let node = root.join(random.pick(&["event3", "event12", "event7", "event20", "js0", "mouse1"]));
            let device = node.join("device/capabilities");
            fs::create_dir_all(&device).unwrap();
            let mut write = |file: &str, texts: &[&str]| {
                if random.chance(95) {
                    fs::write(device.join(file), random.pick(texts)).unwrap();
                }
            };
            write("../name", &["Sony DualSense Wireless Controller\n", "DualSense Edge\n", "Keyboard\n", "sony dualsense\n"]);
            write("abs", &["3003f\n", "3f\n", "24", "4\n", "0\n", "260800000000003\n", "1 3003f\n", "\n"]);
            write("key", &["7fdb000000000000 0 0 0 0\n", "0 0\n", "0\n", "1 0\n", ""]);
        }
        json!({ "op": "inputNode", "folder": root })
    }).collect();
    let original = ask_original("nodes", &requests);
    assert!(original.iter().filter(|node| !node.is_null()).count() > 40);
    compare(&requests, &original, |request| json!(find_node(Path::new(request["folder"].as_str().unwrap()))));
}

/// A program: an empty file of some size, so that it takes no space.
fn program(random: &mut Random, path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let native = path.extension().is_none();
    fs::write(path, if native && random.chance(80) { "\x7fELF" } else { "MZ??" }).unwrap();
    let size = random.pick(&[1_000, 70_000, 5_000_000, 5_000_001, 90_000_000]);
    fs::OpenOptions::new().write(true).open(path).unwrap().set_len(size).unwrap();
    let mode = if random.chance(80) { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn install(random: &mut Random, folder: &Path) {
    let programs = [
        "Game.exe", "Portal.exe", "portal2.EXE", "unins000.exe", "UnityCrashHandler64.exe", "bin/x64/Hades.exe",
        "a/b/c/d/Deep.exe", "a/b/c/d/e/TooDeep.exe", "game", "hades", "bin/hades", "data.txt", "7za.exe", "7zip.exe",
        "ä.exe", "B.exe", "a.exe", "Setup.exe", "run.sh", "redist/vcredist_x64.exe", "Copy/Game.exe",
    ];
    for _ in 0..random.below(7) {
        let name = random.pick(&programs);
        program(random, &folder.join(name));
    }
}

fn write(path: &Path, text: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn steam_files(random: &mut Random, root: &Path, library: &Path, names: &[&str]) {
    write(&root.join("steamapps/libraryfolders.vdf"), format!(
        "\"libraryfolders\"\n{{\n \"0\" {{ \"path\"\t\t\"{}\" }}\n \"1\" {{\n\"Path\" \"{}\" \"apps\" {{ \"1\" \"2\" }} }} }}",
        root.display(), library.display(),
    ));
    for id in 0..random.below(8) {
        let library = random.pick(&[root, library]);
        let name = random.pick(names);
        let folder = random.pick(&["Hades", "Portal 2", "Größe", ""]);
        let manifest = format!(
            "\"AppState\"\n{{\n\"appid\" \"{}\"\n\"name\"\t\"{}\"\n\"StateFlags\" \"{}\"\n{} }}",
            random.pick(&[id.to_string(), id.to_string(), String::new()]), name.replace('"', "\\\""),
            random.pick(&["4", "4", "6", "1026", "", "x"]),
            if random.chance(90) { format!("\"installdir\" \"{folder}\"") } else { String::new() },
        );
        let file = random.pick(&[format!("appmanifest_{id}.acf"), format!("appmanifest_{id}.acf"), format!("appmanifest_{id}.acf.tmp")]);
        write(&library.join("steamapps").join(file), manifest);
        if !folder.is_empty() {
            install(random, &library.join("steamapps/common").join(folder));
        }
        let cover = random.pick(&["{}_library_600x900.jpg", "{}/library_600x900.jpg", "{}/library_capsule.jpg", "{}/ab12/library_capsule.jpg", "{}/x.jpg"]);
        write(&root.join("appcache/librarycache").join(cover.replace("{}", &id.to_string())), "");
    }
}

fn heroic_files(random: &mut Random, root: &Path, legendary: &Path, games: &Path, names: &[&str]) {
    let mut lists = [vec![], vec![], vec![], vec![]];
    let mut epic = Map::new();
    for id in 0..random.below(8) {
        let id = format!("id{id}");
        let folder = games.join(random.pick(&["Hades", "Portal"]));
        install(random, &folder);
        let mut about = json!({ "app_name": id, "title": random.pick(names) });
        if random.chance(70) {
            about["art_cover"] = random.pick(&["https://a/b.jpg", "http://a/b.jpg", "file"]).into();
        }
        let program = random.pick(&[json!("Hades.exe"), json!(r"bin\x64\Hades.exe"), json!("a/GAME.EXE"), Value::Null]);
        let broken = random.chance(5);
        match random.below(3) {
            0 => {
                epic.insert(id, if broken { json!(5) } else {
                    json!({ "title": random.pick(&[json!("Epic"), Value::Null]), "install_path": folder, "executable": program })
                });
                lists[0].push(about);
            }
            1 => {
                lists[1].push(if broken { json!([]) } else { json!({ "appName": id, "install_path": folder }) });
                if random.chance(80) {
                    lists[2].push(about);
                }
            }
            _ => {
                about["install"] = random.pick(&[json!({ "executable": program }), Value::Null]);
                lists[3].push(if broken { json!({ "title": 5 }) } else { about });
            }
        }
    }
    let [library, gog, gog_library, own] = lists;
    let mut save = |path: PathBuf, value: Value| {
        if random.chance(90) {
            write(&path, if random.chance(95) { value.to_string() } else { "{".into() });
        }
    };
    save(root.join("store_cache/legendary_library.json"), json!({ "library": library }));
    save(root.join("gog_store/installed.json"), json!({ "installed": gog }));
    save(root.join("store_cache/gog_library.json"), json!({ "games": gog_library }));
    save(root.join("sideload_apps/library.json"), json!({ "games": own }));
    save(legendary.join("installed.json"), Value::Object(epic));
}

fn lutris_files(random: &mut Random, root: &Path, games: &Path, names: &[&str]) {
    fs::create_dir_all(root).unwrap();
    let database = rusqlite::Connection::open(root.join("pga.db")).unwrap();
    if random.chance(80) {
        database.execute("CREATE TABLE games (name, slug, configpath, installed)", []).unwrap();
    }
    for id in 0..random.below(6) {
        let settings = format!("{}-{}", random.pick(&["hades", "final-fantasy-vii", "x"]), random.pick(&["1790796165", "12345", "2"]));
        let (slug, name) = (format!("slug{id}"), random.pick(names));
        if random.chance(80) {
            let slug = random.chance(90).then_some(&slug);
            let installed = i32::from(random.chance(80));
            let _ = database.execute("INSERT INTO games VALUES (?, ?, ?, ?)", (name, slug, &settings, installed));
        }
        let folder = games.join("Hades");
        install(random, &folder);
        let program = folder.join(random.pick(&["Game.exe", "bin/hades", "start.sh"]));
        let line = random.pick(&["  exe: {}\n", "  exe: '{}'\n", "  exe: \"{}\"  \n", "  args: x\n", "\n  exe:    {}\r\n"]);
        let start = random.pick(&["game:\n", "game:\n  prefix: /x\n", "wine:\n", "system:\n  exe: no\ngame:\r\n", "game: {}\n"]);
        let text = format!("{start}{}wine:\n  exe: other\n", line.replace("{}", program.to_str().unwrap()));
        write(&root.join("games").join(format!("{settings}.yml")), text);
        write(&root.join(random.pick(&["coverart", "banners", "x"])).join(format!("{slug}.{}", random.pick(&["jpg", "png"]))), "");
    }
}

fn epic_files(random: &mut Random, root: &Path, games: &Path, names: &[&str]) {
    for id in 0..random.below(6) {
        let mut game = json!({ "DisplayName": random.pick(names), "AppName": format!("app{id}"), "InstallLocation": games.join("Portal") });
        if random.chance(80) {
            game["AppCategories"] = random.pick(&[json!(["public", "games"]), json!(["engines"]), json!([])]);
        }
        game["LaunchExecutable"] = random.pick(&[json!("Portal.exe"), json!("Binaries/Win64/Portal.exe"), json!("")]);
        game["bIsIncompleteInstall"] = random.pick(&[json!(false), json!(false), json!(true)]);
        let text = if random.chance(95) { game.to_string() } else { "?".into() };
        write(&root.join(format!("{id}.{}", random.pick(&["item", "ITEM", "txt"]))), text);
    }
}

#[test]
fn installed_game_lists() {
    let mut random = Random(65);
    let folder = Folder::new("games-installed");
    let names = [
        "Hades™", "HADES", "Portal  2", "Proton 9.0", "Protonium", "Steam Linux Runtime 3.0", "Größe®", "A \"B\"", "Final Fantasy VII",
        "Celeste", "Steamworks Common Redistributables",
    ];
    let requests: Vec<_> = (0..250).map(|index| {
        let root = folder.0.join(index.to_string());
        let games = root.join("games");
        let path = |name: &str| root.join(name);
        if random.chance(80) {
            steam_files(&mut random, &path("steam"), &path("library"), &names);
        }
        if random.chance(80) {
            heroic_files(&mut random, &path("heroic"), &path("legendary"), &games, &names);
        }
        if random.chance(80) {
            lutris_files(&mut random, &path("lutris"), &games, &names);
        }
        if random.chance(80) {
            epic_files(&mut random, &path("epic"), &games, &names);
        }
        json!({ "op": "installed", "roots": {
            "steam": [path("none"), path("steam")], "heroic": [path("heroic")], "legendary": [path("none"), path("legendary")],
            "lutris": [path("lutris")], "epic": [path("epic"), path("none")],
        } })
    }).collect();
    let original = ask_original("installed", &requests);
    let found: usize = original.iter().map(|games| games.as_array().unwrap().len()).sum();
    assert!(found > 700, "{found}");
    compare(&requests, &original, |request| {
        let paths = |name: &str| strings(&request["roots"][name]).into_iter().map(PathBuf::from).collect();
        json!(installed_games::scan(&Roots {
            steam: paths("steam"), heroic: paths("heroic"), legendary: paths("legendary"),
            lutris: paths("lutris"), epic: paths("epic"),
        }))
    });
}

#[test]
fn game_names() {
    let names = json!([
        "/home/u/Games/Cyberpunk 2077/bin/x64/Cyberpunk2077.exe", r"C:\Program Files (x86)\Game\game.exe", "/opt/x.sh", "game.x86_64",
        r"D:\Spiele\Hades\Hades.exe", "/home/game", "", "/", "Big™ Game .bin", "/a/b/Release/Retail/Win64/x.EXE", "x.tar.exe",
        "unins000.exe", "7z.exe", "7za.exe", "7zip.exe", "7zab.exe", "MySetup.exe", "Game-Installer.exe", "dotnetfx.exe", "EasyAntiCheat_Setup.exe",
        "benchmark.exe", "mybenchmark.exe", "crashpad_handler", "vc_redist.x64.exe", "Hades.exe", "\u{feff} a\u{a0}b\u{3000} c ", "ÄSetup",
        "UE4PrereqSetup_x64.exe", "EOSBootstrapper.exe", "quicksfv.exe", "/x/launcher/exe/dist/y",
    ]);
    let requests = [json!({ "op": "names", "names": names })];
    compare(&requests, &ask_original("names", &requests), |request| {
        json!(strings(&request["names"]).into_iter().map(|name| json!([
            installed_games::suggest_title(name), installed_games::is_likely_junk(name), installed_games::normalize_title(name),
        ])).collect::<Vec<_>>())
    });
}

#[test]
fn steam_input_setting() {
    let mut random = Random(66);
    let folder = Folder::new("steam-input");
    let requests: Vec<_> = (0..300).map(|index| {
        let root = folder.0.join(index.to_string());
        for (number, bus) in [(0, "vhci_hcd.0/usb1"), (1, "pci0000:00/usb3"), (2, "vhci_hcd.x/usb1")] {
            let device = root.join("sys/devices").join(bus).join(number.to_string());
            fs::create_dir_all(&device).unwrap();
            let hidraw = root.join(format!("sys/class/hidraw/hidraw{number}"));
            fs::create_dir_all(&hidraw).unwrap();
            if number > 0 || random.chance(80) {
                symlink(&device, hidraw.join("device")).unwrap();
            }
        }
        for process in 1..4 {
            let process = root.join(format!("proc/{process}"));
            write(&process.join("comm"), random.pick(&["steam\n", "steam\n", "steamwebhelper\n", "bash\n"]));
            fs::create_dir_all(process.join("fd")).unwrap();
            for file in 0..random.below(3) {
                let target = root.join("dev").join(random.pick(&["hidraw0", "hidraw0", "hidraw1", "null"]));
                symlink(target, process.join(format!("fd/{file}"))).unwrap();
            }
        }
        let home = root.join("home");
        for (age, account) in (0..random.below(3)).enumerate() {
            let steam = random.pick(&[".local/share/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"]);
            let file = home.join(steam).join(format!("userdata/{account}/config/localconfig.vdf"));
            write(&file, random.pick(&[
                "{\n\t\"SteamController_PSSupport\"\t\t\"2\"\n}", "\"SteamController_PSSupport\" \"2\"", "\"SteamController_PSSupport\" \"1\"",
                "\"x\" \"SteamController_PSSupport\" \"2\"", "\"SteamController_PSSupport\" \"\"", "",
            ]));
            let time = std::time::SystemTime::now() - Duration::from_secs(100 * age as u64);
            fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        }
        json!({ "op": "steam", "home": home, "root": root })
    }).collect();
    let original = ask_original("steam", &requests);
    assert!(original.iter().filter(|active| **active == true).count() > 20);
    compare(&requests, &original, |request| {
        let path = |name: &str| Path::new(request[name].as_str().unwrap());
        json!(steam_input::takes_over(path("home"), path("root")))
    });
}

#[test]
fn covers() {
    let mut random = Random(67);
    let folder = Folder::new("covers");
    let picture = folder.0.join("Cover.JPEG");
    fs::write(&picture, "picture").unwrap();
    let odd = folder.0.join("cover.gif");
    fs::write(&odd, "gif").unwrap();
    let requests: Vec<_> = (0..500).map(|index| {
        let steps: Vec<_> = (0..1 + random.below(8)).map(|_| {
            let id = random.pick(&["hades", "a/b", "größe"]);
            let key = random.pick(&["", "key", "key"]);
            let url = random.pick(&["https://x/a.png", "https://x/a.JPEG?b=c", "https://x/a.webp", "https://x/a", "http://x/a.png"]);
            let mut api = |data: Value| match random.below(10) {
                0 => json!([401, ""]),
                1 => json!([500, "x"]),
                2 => json!([200, "{\"success\":false}"]),
                3 => json!([200, "{"]),
                _ => json!([200, json!({ "success": true, "data": data }).to_string()]),
            };
            let games = api(json!([{ "id": 5, "name": "Hades" }, { "id": "x", "name": "no" }, 7, { "id": 6.5, "name": "Two", "x": 1 }]));
            let nothing = api(json!([]));
            let grids = api(json!([{ "x": 1 }, { "url": url }, { "url": "https://no" }]));
            let image = random.pick(&[json!([200, "image"]), json!([200, "other"]), json!([404, ""])]);
            let keyless = random.pick(&[json!([200, json!(url).to_string()]), json!([200, "null"]), json!([404, ""]), json!([200, "{"])]);
            let term = random.pick(&["Hades", " Größe & (Co)! ", "  "]);
            match random.below(6) {
                0 => json!(["search", [key, term], [random.pick(&[games, nothing])]]),
                1 => json!(["apply", [key, id, { "id": 5, "name": "Hades" }], [grids, image]]),
                2 => {
                    // A blank name is only looked up with a key.
                    let found = keyless[0] == 200 && keyless[1].as_str().unwrap().starts_with("\"https:");
                    let answers = if found { json!([keyless, image, games, grids, image]) } else { json!([keyless, games, grids, image]) };
                    json!(["find", [key, id, if term == "  " { "x" } else { term }], answers])
                }
                3 => json!(["applyFromUrl", [id, url, "Game"], [image]]),
                4 => json!(["applyFromFile", [id, random.pick(&[&picture, &odd]), "Game"], []]),
                _ => json!(["remove", [id], []]),
            }
        }).collect();
        json!({ "op": "artwork", "folder": folder.0.join(index.to_string()), "steps": steps })
    }).collect();
    let original = ask_original("covers", &requests);
    compare(&requests, &original, |request| {
        let store = Artwork::open(PathBuf::from(request["folder"].as_str().unwrap())).unwrap();
        json!(request["steps"].as_array().unwrap().iter().map(|step| {
            let asked = RefCell::new(Vec::new());
            let get = |url: &str, key: Option<&str>, _: usize| {
                let reply = &step[2][asked.borrow().len()];
                asked.borrow_mut().push(json!([url, key.map(|key| format!("Bearer {key}"))]));
                Ok(Reply { status: reply[0].as_u64().unwrap() as u16, body: reply[1].as_str().unwrap().into() })
            };
            let args = &step[1];
            let arg = |index: usize| args[index].as_str().unwrap_or_default();
            let result = match step[0].as_str().unwrap() {
                "search" => artwork::search(&get, arg(0), arg(1)).map(|games| json!(games)),
                "apply" => store.apply(&get, arg(0), arg(1), &Game { id: 5.into(), name: "Hades".into() }).map(|entry| json!(entry)),
                "find" => store.find(&get, arg(0), arg(1), arg(2)).map(|entry| json!(entry)),
                "applyFromUrl" => store.apply_url(&get, arg(0), arg(1), arg(2)).map(|entry| json!(entry)),
                "applyFromFile" => store.apply_file(arg(0), Path::new(arg(1)), arg(2)).map(|entry| json!(entry)),
                _ => {
                    store.remove(arg(0));
                    Ok(Value::Null)
                }
            };
            json!([result.unwrap_or_else(error_text), asked.into_inner(), store.data_urls()])
        }).collect::<Vec<_>>())
    });
}

/// Answers each command with fixed text and notes what it was asked.
fn fake_vdsd(socket: &Path, replies: Value) -> Arc<Mutex<Vec<Value>>> {
    let listener = UnixListener::bind(socket).unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let noted = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let reply = replies[request["command"].as_str().unwrap()].as_str().unwrap_or("{\"OK\":true}\n").to_owned();
            noted.lock().unwrap().push(request);
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    asked
}

#[test]
fn daemon() {
    let mut random = Random(68);
    let folder = Folder::new("vdsd");
    let addresses = ["AA:BB:CC:00:11:22", "10:BB:CC:00:11:22", "AA:0B:CC:00:11:22"];
    let mut servers = Vec::new();
    let requests: Vec<_> = (0..300).map(|index| {
        let mut lines = |make: &mut dyn FnMut(&mut Random) -> Value| -> String {
            (0..random.below(4)).map(|_| format!("{}\n", make(&mut random))).collect()
        };
        let list = lines(&mut |random| json!({
            "address": random.pick(&addresses), "connected": random.chance(50), "path": "/p", "profile": random.pick(&["ds5", ""]), "ports": [0, 1],
        }));
        let targets = lines(&mut |random| json!({
            "address": random.pick(&[addresses[0], addresses[1], ""]), "name": "DualSense", "online": random.chance(50), "registered": random.chance(50),
        }));
        let failure = random.pick(&["{\"OK\":false,\"error\":\"unknown command: x\"}\n", "{\"OK\":false}\n", "{\"OK\":false,\"error\":\"No.\"}", "", "{", "\n\n"]);
        let bluetooth = json!({
            "OK": true, "mode": random.pick(&["vds", "normal"]), "switching": random.chance(50), "listening": random.chance(50),
            "auto": random.chance(50), "idle_seconds": random.pick(&[json!(60), Value::Null]), "last_error": random.pick(&[json!("x"), Value::Null]),
        });
        let audio = json!({ "OK": true, "ports": [
            {}, { "path": "1-1", "streaming": true, "buffer_ms": 5.5, "mic_startup_ms": 12, "speaker_mono": true, "late_total": "x", "haptics_gain_percent": 150 }, 5,
        ] });
        let log = json!({ "OK": true, "trace_input": true, "trace_output": random.chance(50), "lines": ["a", 5, "b"] });
        let report: Vec<_> = (0..64).map(|_| random.below(256)).collect();
        let mut replies = json!({
            "bluetooth": format!("{bluetooth}\n"), "list": list, "list-targets": targets, "audio": format!("{audio}\n"),
            "log": format!("{log}\n"), "version": random.pick(&["{\"OK\":true,\"version\":\"1.2\"}\n", "{\"OK\":true}\n"]),
            "companion": format!("{}\n", json!({ "OK": true, "report": report })),
        });
        if random.chance(30) {
            let command = random.pick(&["bluetooth", "list", "list-targets", "audio", "log", "version", "companion", "attach", "detach"]);
            replies[command] = failure.into();
        }
        let socket = folder.0.join(format!("{index}.sock"));
        servers.push((socket.clone(), fake_vdsd(&socket, replies)));
        let (step, args) = random.pick(&[
            ("getVdsStatus", json!([])), ("getVdsStatus", json!([])), ("attachVdsController", json!(["AA"])), ("detachVdsController", json!(["AA"])),
            ("setVdsBluetoothMode", json!(["normal"])), ("setVdsBluetoothMode", json!(["vds"])), ("setVdsBluetoothAuto", json!([true, 5.5])),
            ("setVdsBluetoothAuto", json!([false, 99.5])), ("getVdsVersion", json!([])), ("getVdsAudioStats", json!([])),
            ("getVdsDaemonLog", json!([50])), ("setVdsDaemonTrace", json!(["input", true])), ("setVdsDaemonTrace", json!(["output", false])),
            ("transport", json!([3, report])),
        ]);
        json!({ "op": "daemon", "socket": socket, "step": step, "args": args })
    }).collect();
    let taken = |request: &Value| {
        let socket = Path::new(request["socket"].as_str().unwrap());
        let (_, asked) = servers.iter().find(|(path, _)| path == socket).unwrap();
        json!(std::mem::take(&mut *asked.lock().unwrap()))
    };
    let original: Vec<_> = ask_original("daemon", &requests).into_iter().zip(&requests)
        .map(|(answer, request)| json!([answer, taken(request)])).collect();
    // Texts of the JSON parsers differ.
    let known = |mut answer: Value| {
        if answer["error"].as_str().is_some_and(|error| error.contains("JSON") || error.contains("EOF while")) {
            answer["error"] = "syntax".into();
        }
        answer
    };
    let original: Vec<_> = original.into_iter().map(|answer| json!([known(answer[0].clone()), answer[1]])).collect();
    compare(&requests, &original, |request| {
        let socket = request["socket"].as_str().unwrap();
        let vds = Vds::at(socket);
        let args = &request["args"];
        let to_json = |status: app_core::Result<Status>| status.map(|status| json!(status));
        let answer = match request["step"].as_str().unwrap() {
            "getVdsStatus" => Ok(json!(vds.status())),
            "attachVdsController" => to_json(vds.attach("AA")),
            "detachVdsController" => to_json(vds.detach("AA")),
            "setVdsBluetoothMode" => to_json(vds.set_bluetooth_mode(serde_json::from_value(args[0].clone()).unwrap())),
            "setVdsBluetoothAuto" => to_json(vds.set_bluetooth_auto(args[0] == true, args[1].as_f64().unwrap())),
            "getVdsVersion" => Ok(json!(vds.version())),
            "getVdsAudioStats" => Ok(json!(vds.audio_stats())),
            "getVdsDaemonLog" => Ok(json!(vds.daemon_log(50))),
            "setVdsDaemonTrace" => {
                let scope = if args[0] == "input" { TraceScope::Input } else { TraceScope::Output };
                Ok(json!(vds.set_trace(scope, args[1] == true)))
            }
            _ => VdsTransport::open(socket).and_then(|mut transport| {
                let report = transport.get(3)?;
                transport.send(&bytes(&args[1]).try_into().unwrap())?;
                Ok(json!(report))
            }),
        };
        plain(json!([known(answer.unwrap_or_else(error_text)), taken(request)]))
    });

    let hints: Vec<_> = ["vds:x:970:michael,ann", "vds:x:970:", "a:x:1:ann\nvds:x:5:bob, ann\n", "", "vds", "vds:x::ann"].into_iter()
        .flat_map(|groups| [json!([]), json!([970, 5])].map(|session| {
            json!({ "op": "hint", "groups": groups, "user": "ann", "session": session })
        })).collect();
    compare(&hints, &ask_original("hints", &hints), |request| {
        let session: Vec<u32> = serde_json::from_value(request["session"].clone()).unwrap();
        json!(group_hint(request["groups"].as_str().unwrap(), "ann", &session))
    });
}

#[test]
fn larger_audio_blocks() {
    let folder = Folder::new("blocks");
    let file = audio_blocks::path(&folder.0);
    let original = fs::read_to_string(original_folder().join("src/main/audio-blocks.ts")).unwrap();
    let restarts = RefCell::new(0);
    let set = |enabled| audio_blocks::set(&file, enabled, || {
        *restarts.borrow_mut() += 1;
        Ok(())
    }).unwrap();
    assert!(set(true) && set(true));
    let ours = fs::read_to_string(&file).unwrap();
    assert!(original.contains(&format!("`{ours}`")), "the settings differ");
    assert!(!set(false) && !set(false));
    assert_eq!((file.exists(), restarts.into_inner()), (false, 2));
}
