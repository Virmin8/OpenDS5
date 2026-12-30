// SPDX-License-Identifier: AGPL-3.0-only
//! The link to the controller, with a scripted controller that answers,
//! refuses, disappears and returns. bridge.mjs has the same one.

use super::*;
use app_core::bridge::{AudioHaptics, AudioHapticsEvent, Bridge, HidDevice, Host, Transport};
use app_core::keys;
use app_core::protocol::{HostPersonaMode, Report};
use app_core::trigger_engine::{Sink, Trigger};
use app_core::trigger_profiles::Effect;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

type Patches = BTreeMap<usize, u8>;

struct World {
    now: u64,
    present: bool,
    path: String,
    unreadable: u8,
    unwritable: bool,
    refused: BTreeMap<u8, u8>,
    stuck: Vec<u8>,
    stale: bool,
    status: Patches,
    audio: Patches,
    hid: Vec<HidDevice>,
    output_is_bridge: bool,
    output_fails: bool,

    revision: u16,
    ack: Patches,
    event: u8,
    sent: Vec<Report>,
    muted: Vec<bool>,
    outputs: Vec<HostPersonaMode>,
    pressed: Vec<Vec<String>>,
    haptics: Option<AudioHaptics>,
}

fn patches(value: &Value) -> Patches {
    value.as_object().into_iter().flatten()
        .map(|(at, byte)| (at.parse().unwrap(), byte.as_u64().unwrap() as u8)).collect()
}

fn report(id: u8, patches: &Patches) -> Vec<u8> {
    let mut report = vec![0; 64];
    report[..7].copy_from_slice(&[id, b'D', b'S', b'5', b'B', 1, 16]);
    for (at, byte) in patches {
        report[*at] = *byte;
    }
    report
}

impl World {
    fn change(&mut self, step: &Value) {
        self.now += step["advance"].as_u64().unwrap();
        for (key, value) in step["world"].as_object().unwrap() {
            match key.as_str() {
                "present" => self.present = value == true,
                "path" => self.path = value.as_str().unwrap().into(),
                "unreadable" => self.unreadable = value.as_u64().unwrap() as u8,
                "unwritable" => self.unwritable = value == true,
                "refused" => {
                    self.refused = patches(value).into_iter().map(|(id, result)| (id as u8, result)).collect();
                }
                "stuck" => self.stuck = bytes(value),
                "stale" => self.stale = value == true,
                "status" => self.status.extend(patches(value)),
                "audio" => self.audio.extend(patches(value)),
                other => panic!("{other}"),
            }
        }
        self.hid = step["hid"].as_array().unwrap().iter().map(|device| HidDevice {
            path: device["path"].as_str().unwrap().into(),
            vendor_id: device["vendorId"].as_u64().unwrap() as u16,
            product_id: device["productId"].as_u64().unwrap() as u16,
            product: device["product"].as_str().unwrap().into(),
            manufacturer: device["manufacturer"].as_str().unwrap().into(),
            interface: device["interface"].as_i64().unwrap() as i32,
        }).collect();
        self.output_is_bridge = step["output"]["isBridge"] == true;
        self.output_fails = step["output"]["fails"] == true;
    }

    fn get(&self, id: u8) -> app_core::Result<Vec<u8>> {
        if !self.present || self.unreadable == id {
            return Err("read failed".into());
        }
        Ok(match id {
            1 => {
                let [low, high] = self.revision.to_le_bytes();
                let mut patches = Patches::from([(17, low), (18, high)]);
                patches.extend(&self.status);
                report(1, &patches)
            }
            3 => report(3, &self.ack),
            8 => report(8, &self.audio),
            _ => vec![4, self.event],
        })
    }

    fn send(&mut self, report: &Report) -> app_core::Result<()> {
        if !self.present || self.unwritable {
            return Err("write failed".into());
        }
        self.sent.push(*report);
        let (command, sequence) = (report[7], report[8]);
        let result = self.refused.get(&command).copied().unwrap_or(0);
        if result == 0 {
            if !self.stuck.contains(&command) {
                self.revision = self.revision.wrapping_add(1);
            }
            let value = report[9];
            match command {
                0x21 => self.status.extend([(48, value)]),
                0x1b => self.status.extend([(51, value)]),
                0x08 => self.status.extend([(31, report[11]), (32, report[12]), (33, report[13]), (34, value)]),
                0x09 => self.status.extend([(59, value)]),
                _ => {}
            }
        }
        let [low, high] = self.revision.to_le_bytes();
        let sequence = if self.stale { sequence ^ 1 } else { sequence };
        self.ack = [(7, command), (8, sequence), (9, result), (11, low), (12, high)].into();
        Ok(())
    }
}

#[derive(Clone)]
struct Computer(Arc<Mutex<World>>);

struct Link(Computer, String);

impl Transport for Link {
    fn path(&self) -> &str {
        &self.1
    }
    fn get(&mut self, report_id: u8) -> app_core::Result<Vec<u8>> {
        self.0.0.lock().unwrap().get(report_id)
    }
    fn send(&mut self, report: &Report) -> app_core::Result<()> {
        self.0.0.lock().unwrap().send(report)
    }
}

impl Host for Computer {
    fn now(&self) -> u64 {
        self.0.lock().unwrap().now
    }
    fn open(&mut self) -> app_core::Result<Box<dyn Transport>> {
        let world = self.0.lock().unwrap();
        if world.present { Ok(Box::new(Link(self.clone(), world.path.clone()))) } else { Err("no device".into()) }
    }
    fn hid_devices(&mut self) -> Vec<HidDevice> {
        self.0.lock().unwrap().hid.clone()
    }
    fn press_keys(&mut self, codes: Vec<u8>) {
        self.0.lock().unwrap().pressed.extend(keys::linux_command(&codes));
    }
    fn set_mic_muted(&mut self, muted: bool) {
        self.0.lock().unwrap().muted.push(muted);
    }
    fn set_audio_haptics(&mut self, haptics: Option<AudioHaptics>) {
        self.0.lock().unwrap().haptics = haptics;
    }
    fn output_is_bridge(&mut self) -> bool {
        self.0.lock().unwrap().output_is_bridge
    }
    fn set_output_to_bridge(&mut self, persona: HostPersonaMode) -> app_core::Result<()> {
        let mut world = self.0.lock().unwrap();
        world.outputs.push(persona);
        if world.output_fails { Err("not there".into()) } else { Ok(()) }
    }
}

const SWITCHES: [&str; 32] = [
    "setHapticsEnabled", "setFeedbackBoostEnabled", "setHapticsBufferAuto", "setClassicRumbleEnabled",
    "setClassicRumbleV1Enabled", "setAdaptiveTriggersEnabled", "setSpeakerEnabled", "setMicMute",
    "setDuplexMicEnabled", "setLightbarEnabled", "setLightbarOverrideEnabled", "setLightbarBatteryWarningEnabled",
    "setMuteLedEnabled", "setLedEnabled", "setPlayerLedEnabled", "setIdleDisconnectEnabled",
    "setUsbSuspendDisconnectEnabled", "setSleepKeybindEnabled", "setSpeakerVolumeShortcutEnabled",
    "setProfileShortcutEnabled", "setControllerPowerSavingEnabled", "setTouchpadMouseEnabled",
    "setNotifyLowBattery", "setNotifyControllerConnection", "setNotifyChargeComplete", "setNotifyWeakSignal",
    "setSteamInputNoticeDismissed", "setLaunchAtStartupEnabled", "setStartMinimizedEnabled",
    "setShowBatteryPercentTrayIcon", "setAutoUpdateCheckEnabled", "setControllerPowerSavingEnabled",
];
const SLIDERS: [&str; 11] = [
    "setHapticsGain", "setHapticsBufferLength", "setClassicRumbleGain", "setTriggerEffectIntensity",
    "setSpeakerVolume", "setSpeakerGainLevel", "setMicVolume", "setMicProcessing", "setMicSpeakerGainLevel",
    "setSpeakerBoostDb", "setIdleDisconnectTimeoutMinutes",
];
const BUTTON_CALLS: [&str; 8] = [
    "sleepController", "testClassicRumble", "resetAdaptiveTriggers", "restoreDefaults",
    "restoreButtonRemappingDefaults", "testClassicRumble", "sleepController", "restoreButtonRemappingDefaults",
];
const SETTING_ACTIONS: [&str; 19] = [
    "toggle-audio-haptics", "toggle-lightbar-override", "toggle-mic-mute", "sleep-controller", "persona-dualsense",
    "persona-ds4", "persona-xbox", "speaker-down", "speaker-up", "mic-down", "mic-up", "haptics-down", "haptics-up",
    "rumble-down", "rumble-up", "triggers-down", "triggers-up", "lighting-down", "lighting-up",
];

fn random_chords(random: &mut Random) -> (Value, Value) {
    let mut functions: Vec<_> = SETTING_ACTIONS.iter().enumerate().map(|(i, action)| json!({
        "id": format!("s{i}"), "name": "Set", "type": "controller-setting", "action": action,
        "stepPercent": random.pick(&[5, 10, 20, 50]),
    })).collect();
    for (i, action) in ["play-pause", "next-track", "previous-track", "mute", "volume-up", "volume-down"].iter().enumerate() {
        functions.push(json!({ "id": format!("m{i}"), "name": "Media", "type": "media", "action": action }));
    }
    for i in 0..8 {
        let keys: Vec<_> = (0..1 + random.below(4)).map(|_| random.pick(&[
            "Ctrl", "Shift", "Alt", "Win", "A", "z", "5", "F1", "F24", "Page Up", "print-screen", "Enter", "Nonsense",
            "Volume Up", "Escape",
        ])).collect();
        functions.push(json!({ "id": format!("k{i}"), "name": "Keys", "type": "keyboard", "keys": keys }));
    }
    let assignments = (0..16).map(|i| json!({
        "id": format!("a{i}"), "kind": "chord", "starter": "ps", "button": RemapButton::ALL[i],
        "functionId": if random.chance(95) { random.pick(&functions)["id"].clone() } else { json!("gone") },
    })).collect();
    (json!(functions), assignments)
}

fn random_call(random: &mut Random) -> Value {
    let id = random.pick(&PROFILE_IDS);
    let name = random.pick(&["New", "", " Two "]);
    match random.below(40) {
        0..12 => json!([random.pick(&SWITCHES), random.chance(50)]),
        12..19 => {
            json!([random.pick(&SLIDERS), random.pick(&[-3.0, 0.0, 1.0, 2.0, 3.0, 5.5, 7.0, 18.0, 60.0, 64.4, 100.0, 150.0, 300.0, 900.0])])
        }
        19 => json!([random.pick(&BUTTON_CALLS)]),
        20 | 21 => json!(["setHostPersonaMode", random.pick(&["dualsense", "ds4", "xbox"])]),
        22 | 23 => json!(["setLightbarColor", random.pick(&["#ff8000", "#ABCDEF", "red"]), random.pick(&[0.0, 33.3, 70.0, 100.0])]),
        24 => json!([
            "setMuteButtonAction", random.pick(&["normal", "keyboard", "quiet", "chord"]), random.pick(&[0, 40, 200]),
            random.pick(&[0, 5, 99]), random.pick(&["tap", "hold"]), random.chance(50),
        ]),
        25..28 => {
            let mut config = json!({});
            for (key, values) in [
                ("enabled", vec![json!(true), json!(true), json!(false)]),
                ("source", vec![json!("system-audio"), json!("controller-audio"), random_source(random)]),
                ("mode", vec![json!("mix"), json!("replace")]),
                ("gainPercent", vec![json!(50), json!(120.5), json!(999)]),
                ("bassFocus", vec![json!("deep"), json!("balanced"), json!("punchy"), json!("wide")]),
                ("response", vec![json!("subtle"), json!("strong")]),
                ("attack", vec![json!("soft"), json!("fast"), json!("sharp")]),
                ("release", vec![json!("tight"), json!("smooth"), json!("long")]),
            ] {
                if random.chance(40) {
                    config[key] = random.pick(&values);
                }
            }
            json!(["setAudioReactiveHapticsConfig", config])
        }
        28 => match random.below(3) {
            0 => json!(["testAdaptiveTriggers", random.pick(&["feedback", "weapon", "vibration"]), random.pick(&["l2", "r2", "both"])]),
            1 => json!(["testAdaptiveTriggers"]),
            _ => json!(["previewAdaptiveTriggerEffect", {
                "mode": random.pick(&["feedback", "weapon", "vibration"]), "target": random.pick(&["l2", "r2", "both"]),
                "startPercent": random.pick(&[0.0, 45.5, 100.0]), "wallPercent": 60, "forcePercent": random.pick(&[-5, 80, 130]),
            }]),
        },
        29 => json!(["applyPreset", random.pick(&["custom", "balanced", "quiet", "no-speaker", "no-haptics", "no-triggers", "lights-off"])]),
        30 => json!([random.pick(&["selectControllerProfile", "deleteControllerProfile", "updateControllerProfile"]), id]),
        31 => json!([random.pick(&["selectControllerProfile", "removeGameSettings", "setStartupControllerProfileId"]), id]),
        32 => json!([random.pick(&["selectButtonRemappingProfile", "deleteButtonRemappingProfile", "updateButtonRemappingProfile"]), id]),
        33 => json!([random.pick(&["renameControllerProfile", "renameButtonRemappingProfile", "ensureGameSettings"]), id, name]),
        34 => json!([random.pick(&["saveControllerProfile", "saveButtonRemappingProfile"]), name]),
        35 => json!(["setButtonRemap", random.pick(&RemapButton::ALL), random.pick(&RemapButton::ALL)]),
        36 => {
            let (functions, assignments) = random_chords(random);
            match random.below(3) {
                0 => json!(["setChordConfiguration", functions, assignments]),
                1 => json!(["setChordFunctions", functions]),
                _ => json!(["setChordAssignments", assignments]),
            }
        }
        37 => json!(["setGameProfileLink", random.pick(&["one", "three"]), random.pick(&[json!(null), json!(id)])]),
        38 => match random.below(5) {
            0 => json!(["setUiScalePercent", random.pick(&[75, 100, 101])]),
            1 => json!(["setUiThemePreset", random.pick(&["kiwi", "x"])]),
            2 => json!(["setSteamGridDbApiKey", " key "]),
            3 => json!(["setTriggerTestMode", random.pick(&["feedback", "weapon", "vibration"])]),
            _ => json!(["setPollingRateMode", random.pick(&["250", "500", "1000"])]),
        },
        _ => {
            let mut effect = random_effect(random);
            if serde_json::from_value::<Effect>(effect.clone()).is_err() {
                effect = json!({ "mode": "off" });
            }
            json!(["effect", effect, random.pick(&["l2", "r2"])])
        }
    }
}

fn random_steps(random: &mut Random) -> Vec<Value> {
    let mut steps = Vec::new();
    let mut uptime = 100u32;
    let mut present = true;
    let mut trouble = false;
    for i in 0..45 {
        let mut status = Map::new();
        let mut world = Map::new();
        let mut patch = |at: usize, byte: u8| status.insert(at.to_string(), byte.into());
        if i == 0 {
            for (at, byte) in [(7, 1), (8, 1), (9, 80), (12, 1), (25, 1), (26, 6), (27, 3), (28, 255), (43, 15), (49, 7), (57, 4)] {
                patch(at, byte);
            }
            present = random.chance(85);
            world.insert("present".into(), present.into());
        }
        uptime = if random.chance(3) { 1 } else { uptime + 1 };
        for (at, byte) in uptime.to_le_bytes().into_iter().enumerate() {
            patch(21 + at, byte);
        }
        for (at, bytes, percent) in [
            (7, &[1, 1, 1, 0][..], 8), (9, &[5, 10, 11, 20, 21, 60, 100, 255], 15), (10, &[0, 0, 1, 2], 10),
            (27, &[1, 3, 3, 4, 0], 2), (6, &[16, 16, 14, 17], 2), (2, &[0x53, 0x53, 9], 1), (48, &[0, 1, 2], 4),
            (49, &[7, 7, 1], 3), (51, &[0, 1], 5), (59, &[0, 1], 4), (31, &[255, 0], 3), (43, &[15, 30], 3),
            (45, &[200, 235, 180], 10), (46, &[1, 1, 0], 10),
        ] {
            // What would keep the bridge away does not last.
            if random.chance(if matches!(at, 2 | 6 | 7 | 27) && i > 0 { percent * 2 } else { percent }) {
                patch(at, random.pick(bytes));
            } else if matches!(at, 2 | 6 | 27) && random.chance(40) {
                patch(at, bytes[1]);
            }
        }
        if random.chance(if present { 5 } else { 50 }) {
            present = !present;
            world.insert("present".into(), present.into());
        }
        if random.chance(3) {
            world.insert("path".into(), random.pick(&["mock://a", "mock://b"]).into());
        }
        if trouble || random.chance(12) {
            trouble = !trouble;
            let command = random.pick(&[0x01, 0x05, 0x06, 0x08, 0x09, 0x0b, 0x0c, 0x1b, 0x1e, 0x21, 0x22, 0x23, 0x25, 0x32, 0x42, 0x46]);
            let problem = if trouble { random.below(6) } else { 9 };
            world.extend([
                ("refused".into(), if problem < 2 { json!({ command.to_string(): 1 + random.below(8) }) } else { json!({}) }),
                ("stuck".into(), if problem == 2 { json!([command]) } else { json!([]) }),
                ("stale".into(), (problem == 3).into()),
                ("unwritable".into(), (problem == 4).into()),
                ("unreadable".into(), json!(if problem == 5 { random.pick(&[1, 3, 8]) } else { 0 })),
            ]);
        }
        if random.chance(8) {
            world.insert("audio".into(), json!({ "10": random.below(2) }));
        }
        world.insert("status".into(), status.into());
        let hid = |product: &str, id: u16| json!({
            "path": "/dev/hidraw1", "vendorId": 0x054c, "productId": id, "product": product, "manufacturer": "Sony", "interface": 3,
        });
        let action = match random.below(20) {
            _ if i == 0 => json!(["poll"]),
            0..9 => json!(["poll"]),
            9 | 10 => json!(["event", random.pick(&[1, 2, 3, 4, 5, 6, 7, 8, 0x30])]),
            11 | 12 => json!(["event", 0x20 + random.below(16)]),
            _ => random_call(random),
        };
        // After an unanswered look for events comes a break of 250 ms.
        let soonest = if action[0] == "event" { 500 } else { 50 };
        steps.push(json!({
            "advance": random.pick(&[500, 500, 500, soonest, 1_000, 2_500, 6_000, 700_000]), "world": world, "action": action,
            "hid": random.pick(&[json!([]), json!([hid("DualSense Wireless Controller", 0x0ce6)]), json!([hid("Mouse", 1)])]),
            "output": { "isBridge": random.chance(60), "fails": random.chance(30) },
        }));
        // The audio goes to the controller itself for a while.
        if random.chance(4) {
            let quiet = |action: Value| json!({ "advance": 500, "world": {}, "action": action, "hid": [], "output": {} });
            steps.push(quiet(json!(["haptics", "system-haptics-bypassed reason=source-is-bridge"])));
            steps.push(quiet(json!(["poll"])));
            steps.push(quiet(json!(["haptics", random.pick(&["status: route-changed", "status: recording-started"])])));
        }
    }
    steps
}

fn take_action(bridge: &mut Bridge<Computer>, world: &Mutex<World>, action: &Value) -> app_core::Result<()> {
    let name = action[0].as_str().unwrap();
    let args = &action.as_array().unwrap()[1..];
    let playing = || world.lock().unwrap().haptics.is_some();
    match name {
        "poll" => bridge.poll(),
        "event" => {
            world.lock().unwrap().event = args[0].as_u64().unwrap() as u8;
            bridge.poll_shortcut();
            world.lock().unwrap().event = 0;
        }
        "haptics" if playing() => {
            let line = args[0].as_str().unwrap();
            if line.contains("bypassed") {
                bridge.audio_haptics_event(AudioHapticsEvent::Bypassed);
            } else {
                if line.contains("route-changed") {
                    bridge.audio_haptics_event(AudioHapticsEvent::RouteChanged);
                }
                if playing() {
                    bridge.audio_haptics_event(AudioHapticsEvent::Playing);
                }
            }
        }
        "haptics" => {}
        "effect" => {
            let effect: Effect = serde_json::from_value(args[0].clone())?;
            bridge.apply(&effect, if args[1] == "l2" { Trigger::L2 } else { Trigger::R2 })?;
        }
        "ensureGameSettings" => {
            use app_core::game_settings::Service;
            bridge.ensure_game_settings(args[0].as_str().unwrap(), args[1].as_str().unwrap())?;
        }
        "removeGameSettings" => bridge.remove_game_settings(args[0].as_str().unwrap())?,
        _ => assert!(bridge.call(name, args)?, "{name}"),
    }
    Ok(())
}

fn play(request: &Value, folder: &Path) -> Vec<Value> {
    std::fs::write(folder.join("settings.json"), request["file"].as_str().unwrap()).unwrap();
    let _ = std::fs::remove_file(folder.join("battery.json"));
    let world = Arc::new(Mutex::new(World {
        now: 1_700_000_000_000,
        present: true,
        path: "mock://a".into(),
        unreadable: 0,
        unwritable: false,
        refused: BTreeMap::new(),
        stuck: vec![],
        stale: false,
        status: Patches::new(),
        audio: Patches::new(),
        hid: vec![],
        output_is_bridge: false,
        output_fails: false,
        revision: 1,
        ack: Patches::new(),
        event: 0,
        sent: vec![],
        muted: vec![],
        outputs: vec![],
        pressed: vec![],
        haptics: None,
    }));
    let host = Computer(world.clone());
    let mut bridge = Bridge::new(host, SettingsStore::open(folder), folder, request["vdsd"] == true);
    request["steps"].as_array().unwrap().iter().map(|step| {
        world.lock().unwrap().change(step);
        let error = take_action(&mut bridge, &world, &step["action"]).err().map(|error| error.to_string());
        let mut snapshot = bridge.snapshot();
        for part in ["settings", "status"] {
            snapshot[part].as_object_mut().map(|part| part.remove("idleDisconnectTimeoutMinutes"));
        }
        if step["action"][0] != "poll" {
            snapshot["diagnostics"].as_object_mut().unwrap().remove("audioStatus");
        }
        let toasts: Vec<_> = bridge.toasts.drain(..).map(|text| json!(["OpenDS5", text])).collect();
        let mut world = world.lock().unwrap();
        let sent: Vec<_> = world.sent.drain(..).map(|report| {
            let hex: String = report[7..].iter().map(|byte| format!("{byte:02x}")).collect();
            let used = hex.len() - report[7..].iter().rev().take_while(|byte| **byte == 0).count() * 2;
            hex[..used].to_owned()
        }).collect();
        let wish = world.haptics.as_ref().map(|haptics| json!({
            "source": haptics.source, "gainPercent": haptics.gain_percent, "bassFocus": haptics.bass_focus,
            "response": haptics.response, "attack": haptics.attack, "release": haptics.release, "persona": haptics.persona,
        }));
        plain(json!({
            "sent": sent, "toasts": toasts, "muted": std::mem::take(&mut world.muted),
            "outputs": std::mem::take(&mut world.outputs), "pressed": std::mem::take(&mut world.pressed),
            "wish": wish, "error": error, "snapshot": snapshot,
        }))
    }).collect()
}

fn bridge(part: u64) {
    // Other sessions, for a longer search.
    let seed: u64 = std::env::var("OPENDS5_SEED").map_or(0, |seed| seed.parse().unwrap());
    let mut random = Random(70 + part + 1_000 * seed);
    let defaults = json!(Settings::default());
    let keys: Vec<String> = defaults.as_object().unwrap().keys().cloned().collect();
    let requests: Vec<_> = (0..150).map(|_| {
        let mut file = random_file(&mut random, &keys);
        if random.chance(70) {
            let (functions, assignments) = random_chords(&mut random);
            file["chordFunctions"] = functions;
            file["chordAssignments"] = assignments;
        }
        json!({ "op": "bridge", "vdsd": random.chance(60), "file": file.to_string(), "steps": random_steps(&mut random) })
    }).collect();
    let original = ask_original(&format!("bridge-{part}-{seed}"), &requests);
    let folder = std::env::temp_dir().join(format!("opends5-bridge-{}-{part}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let (mut sent, mut failed) = (0, 0);
    for (index, (request, original)) in requests.iter().zip(&original).enumerate() {
        for (step, (ours, original)) in play(request, &folder).iter().zip(original.as_array().unwrap()).enumerate() {
            sent += ours["sent"].as_array().unwrap().len();
            failed += usize::from(!ours["error"].is_null());
            if let Some(difference) = difference(ours, original, String::new()) {
                let steps = &request["steps"].as_array().unwrap()[..=step];
                let actions: Vec<_> = steps.iter().rev().take(6).map(|step| step["action"].to_string()).collect();
                panic!(
                    "session {index}, step {step}, vdsd {}: {difference:.1500}\nstate {} {}\nlast actions: {actions:#.600?}\nstep: {:.1500}\nours {:.1500}\noriginal {:.1500}",
                    request["vdsd"], ours["snapshot"]["state"], ours["snapshot"]["message"], steps[step], ours["sent"].to_string(), original["sent"].to_string(),
                );
            }
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(sent > 5_000 && failed > 50, "too little happened: {sent} commands, {failed} failures");
}

#[test]
fn bridge_1() {
    bridge(1);
}

#[test]
fn bridge_2() {
    bridge(2);
}

#[test]
fn bridge_3() {
    bridge(3);
}
