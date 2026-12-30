// SPDX-License-Identifier: AGPL-3.0-only
//! Sound for the controller through PipeWire's programs. Channels 1 and 2 of
//! the virtual controller are its speaker, 3 and 4 its haptics.

use crate::bridge::{AudioHaptics, AudioHapticsEvent};
use crate::settings::{BassFocus, HapticsAttack, HapticsRelease, HapticsResponse};
use crate::sound::{Session, test_haptics};
use crate::{Result, command};
use serde_json::Value;
use std::collections::HashSet;
use std::f64::consts::{FRAC_1_SQRT_2, PI};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

const SAMPLE_RATE: f64 = 48_000.0;
const COMMAND_TIMEOUT: Duration = Duration::from_millis(2_500);
const TEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Quieter than this counts as silence, which must not buzz.
const SILENCE: f64 = 0.003;
/// Bass is far below full scale, and vdsd rounds haptics to 8 bits.
const DRIVE: f64 = 4.0;

pub struct Output {
    id: u64,
    name: String,
}

fn is_bridge(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("dualsense") || name.contains("vds")
}

fn objects() -> Result<Value> {
    Ok(serde_json::from_str(&command::text(&mut command::program("pw-dump"), COMMAND_TIMEOUT)?)?)
}

fn nodes<'a>(objects: &'a Value, class: &'a str) -> impl Iterator<Item = (&'a Value, &'a Value)> {
    objects.as_array().into_iter().flatten().filter_map(move |object| {
        let properties = &object["info"]["props"];
        let wanted = object["type"] == "PipeWire:Interface:Node" && properties["media.class"] == class;
        wanted.then_some((object, properties))
    })
}

/// The controller among PipeWire's objects, rather the device than a filter.
pub fn find_output(objects: &Value) -> Option<Output> {
    let bridges = nodes(objects, "Audio/Sink").filter(|(_, properties)| {
        ["node.name", "node.description", "device.product.name"].iter()
            .any(|key| properties[key].as_str().is_some_and(is_bridge))
    });
    let outputs = bridges.map(|(object, properties)| Output {
        id: object["id"].as_u64().unwrap_or(0),
        name: properties["node.name"].as_str().unwrap_or_default().into(),
    });
    let mut outputs: Vec<_> = outputs.collect();
    let device = outputs.iter().position(|output| output.name.starts_with("alsa_output"));
    (!outputs.is_empty()).then(|| outputs.swap_remove(device.unwrap_or(0)))
}

fn output() -> Result<Output> {
    find_output(&objects()?).ok_or_else(|| {
        "DualSense audio sink not found. Set the controller card profile to pro-audio (wpctl set-profile).".into()
    })
}

/// Whether the default output is the controller.
pub fn output_is_bridge() -> bool {
    let mut inspect = command::program("wpctl");
    let text = command::text(inspect.args(["inspect", "@DEFAULT_AUDIO_SINK@"]), COMMAND_TIMEOUT);
    text.unwrap_or_default().lines().any(|line| {
        ["node.name = ", "node.description = "].iter()
            .any(|key| line.split_once(key).is_some_and(|(_, value)| is_bridge(value)))
    })
}

pub fn set_output_to_bridge() -> Result<()> {
    let id = output()?.id.to_string();
    command::text(command::program("wpctl").args(["set-default", &id]), COMMAND_TIMEOUT).map(drop)
}

/// Mutes the controller's microphone for the computer's programs.
pub fn set_mic_muted(muted: bool) -> Result<()> {
    let list = command::text(command::program("pactl").args(["list", "short", "sources"]), COMMAND_TIMEOUT)?;
    for source in list.lines().filter_map(|line| line.split('\t').nth(1)).filter(|name| is_mic(name)) {
        let mute = if muted { "1" } else { "0" };
        command::text(command::program("pactl").args(["set-source-mute", source, mute]), COMMAND_TIMEOUT)?;
    }
    Ok(())
}

/// Neither the monitor of its speaker nor another device.
pub fn is_mic(source: &str) -> bool {
    let name = source.to_lowercase();
    source.starts_with("alsa_input.") && (name.contains("dualsense") || name.contains("wireless_controller"))
}

pub fn sessions() -> Result<Vec<Session>> {
    Ok(find_sessions(&objects()?))
}

pub fn find_sessions(objects: &Value) -> Vec<Session> {
    let bridge = find_output(objects).map(|output| output.name).unwrap_or_default();
    let mut seen = HashSet::new();
    nodes(objects, "Stream/Output/Audio").filter_map(|(object, properties)| {
        let text = |key: &str| {
            let text = properties[key].as_str().map(str::trim).filter(|text| !text.is_empty());
            text.map(str::to_owned)
        };
        let id = &properties["application.process.id"];
        let process_id = id.as_u64().or_else(|| id.as_str()?.trim().parse().ok()).filter(|id| *id > 0)?;
        let display_name = text("application.name").or_else(|| text("node.name")).unwrap_or_else(|| "Unknown".into());
        seen.insert((process_id, display_name.clone())).then(|| Session {
            process_id,
            display_name,
            executable_name: text("application.process.binary"),
            process_path: None,
            icon_path: None,
            icon_data_url: None,
            session_identifier: text("node.name"),
            session_instance_identifier: Some(object["id"].to_string()),
            state: if object["info"]["state"] == "running" { "active" } else { "inactive" },
            endpoint_name: text("target.object").unwrap_or_else(|| bridge.clone()),
            is_selected: false,
        })
    }).collect()
}

/// A low-pass filter of second order.
struct LowPass {
    b0: f64,
    b1: f64,
    a1: f64,
    a2: f64,
    inputs: [f64; 2],
    outputs: [f64; 2],
}

impl LowPass {
    fn new(cutoff: f64) -> Self {
        let w0 = 2.0 * PI * cutoff / SAMPLE_RATE;
        let alpha = w0.sin() / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - w0.cos()) / 2.0 / a0,
            b1: (1.0 - w0.cos()) / a0,
            a1: -2.0 * w0.cos() / a0,
            a2: (1.0 - alpha) / a0,
            inputs: [0.0; 2],
            outputs: [0.0; 2],
        }
    }

    fn step(&mut self, input: f64) -> f64 {
        let output = self.b0 * input + self.b1 * self.inputs[0] + self.b0 * self.inputs[1]
            - self.a1 * self.outputs[0] - self.a2 * self.outputs[1];
        self.inputs = [input, self.inputs[0]];
        self.outputs = [output, self.outputs[0]];
        output
    }
}

/// Turns stereo sound into haptics.
pub struct Processor {
    filters: [LowPass; 2],
    envelope: f64,
    attack: f64,
    release: f64,
    gain: f64,
}

impl Processor {
    pub fn new(config: &AudioHaptics) -> Self {
        let cutoff = match config.bass_focus {
            BassFocus::Deep => 80.0,
            BassFocus::Balanced => 160.0,
            BassFocus::Punchy => 240.0,
            BassFocus::Wide => 400.0,
        };
        let response = match config.response {
            HapticsResponse::Subtle => 0.6,
            HapticsResponse::Balanced => 1.0,
            HapticsResponse::Strong => 1.5,
        };
        let attack = match config.attack {
            HapticsAttack::Soft => 30.0,
            HapticsAttack::Balanced => 15.0,
            HapticsAttack::Fast => 8.0,
            HapticsAttack::Sharp => 3.0,
        };
        let release = match config.release {
            HapticsRelease::Tight => 60.0,
            HapticsRelease::Balanced => 120.0,
            HapticsRelease::Smooth => 250.0,
            HapticsRelease::Long => 450.0,
        };
        let coefficient = |ms: f64| (-1.0 / (SAMPLE_RATE * (ms / 1_000.0))).exp();
        Self {
            filters: [LowPass::new(cutoff), LowPass::new(cutoff)],
            envelope: 0.0,
            attack: coefficient(attack),
            release: coefficient(release),
            gain: f64::from(config.gain_percent.min(200)) / 100.0 * response * DRIVE,
        }
    }

    pub fn configure(&mut self, config: &AudioHaptics) {
        *self = Self { envelope: self.envelope, ..Self::new(config) };
    }

    /// Four channels, the speaker's silent.
    pub fn frame(&mut self, stereo: [f32; 2]) -> [f32; 4] {
        let left = self.filters[0].step(f64::from(stereo[0]));
        let right = self.filters[1].step(f64::from(stereo[1]));
        let peak = left.abs().max(right.abs());
        let coefficient = if peak > self.envelope { self.attack } else { self.release };
        self.envelope = coefficient * self.envelope + (1.0 - coefficient) * peak;
        let gain = if self.envelope < SILENCE { 0.0 } else { self.gain };
        [0.0, 0.0, (left * gain).tanh() as f32, (right * gain).tanh() as f32]
    }
}

fn bytes(frame: [f32; 4]) -> impl Iterator<Item = u8> {
    frame.into_iter().flat_map(f32::to_le_bytes)
}

fn player(target: &str) -> Command {
    let mut player = command::program("pw-play");
    player.args(["--raw", "--target", target, "--format", "f32", "--rate", "48000"])
        .args(["--channels", "4", "--channel-map", "FL,FR,RL,RR"]);
    player
}

struct Playing {
    processor: Processor,
    children: Vec<Child>,
    stopped: bool,
}

impl Playing {
    fn end(&mut self) {
        for mut child in self.children.drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn lock(playing: &Mutex<Playing>) -> MutexGuard<'_, Playing> {
    playing.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Haptics that follow the computer's sound, until dropped.
pub struct HapticsPlayer {
    playing: Arc<Mutex<Playing>>,
}

impl HapticsPlayer {
    pub fn start(config: &AudioHaptics, event: impl Fn(AudioHapticsEvent) + Send + 'static) -> Self {
        let playing = Playing { processor: Processor::new(config), children: vec![], stopped: false };
        let playing = Arc::new(Mutex::new(playing));
        let shared = playing.clone();
        thread::spawn(move || {
            let result = follow(&shared, || event(AudioHapticsEvent::Playing));
            let mut playing = lock(&shared);
            playing.end();
            if !playing.stopped {
                drop(playing);
                let reason = result.err().map_or_else(|| "The capture stream ended.".into(), |error| error.to_string());
                event(AudioHapticsEvent::Stopped(reason));
            }
        });
        Self { playing }
    }

    pub fn configure(&self, config: &AudioHaptics) {
        lock(&self.playing).processor.configure(config);
    }
}

impl Drop for HapticsPlayer {
    fn drop(&mut self) {
        let mut playing = lock(&self.playing);
        playing.stopped = true;
        playing.end();
    }
}

fn follow(shared: &Mutex<Playing>, started: impl FnOnce()) -> Result<()> {
    const FRAME: usize = 8;
    let target = output()?.name;
    let mut recorder = command::program("pw-record");
    recorder.args(["--raw", "-P", "{ stream.capture.sink = true }", "--format", "f32", "--rate", "48000"])
        .args(["--channels", "2", "--latency", "256", "-"]);
    let (mut sound, mut haptics) = {
        let mut playing = lock(shared);
        if playing.stopped {
            return Ok(());
        }
        let mut recorder = recorder.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let sound = recorder.stdout.take().ok_or("no output")?;
        playing.children.push(recorder);
        let mut player = player(&target);
        player.args(["--latency", "256", "-"]);
        let mut player = player.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let haptics = player.stdin.take().ok_or("no input")?;
        playing.children.push(player);
        (sound, haptics)
    };
    // The first sound may come much later.
    started();
    let mut pending = Vec::new();
    let mut chunk = [0; 16_384];
    loop {
        let size = sound.read(&mut chunk)?;
        if size == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..size]);
        let (frames, rest) = pending.as_chunks::<FRAME>();
        let output: Vec<u8> = {
            let processor = &mut lock(shared).processor;
            frames.iter().flat_map(|frame| {
                let [a, b, c, d, e, f, g, h] = *frame;
                bytes(processor.frame([f32::from_le_bytes([a, b, c, d]), f32::from_le_bytes([e, f, g, h])]))
            }).collect()
        };
        pending = rest.to_vec();
        haptics.write_all(&output)?;
    }
}

/// Waits for a test to end.
fn finish(mut child: Child) -> Result<()> {
    let deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(format!("pw-play failed: {status}").into()),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                child.wait()?;
                return Err("The test timed out.".into());
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// The controller's microphone among PipeWire's objects.
pub fn find_mic(objects: &Value) -> Option<String> {
    nodes(objects, "Audio/Source").filter_map(|(_, properties)| properties["node.name"].as_str())
        .find(|name| is_mic(name)).map(str::to_owned)
}

/// Plays the controller's microphone on the default output until `stopped`.
pub fn listen_to_mic(stopped: &dyn Fn() -> bool) -> Result<()> {
    let mic = find_mic(&objects()?).ok_or("DualSense microphone unavailable")?;
    let mut listen = command::program("pw-loopback");
    listen.args(["--name", "OpenDS5 microphone test", "--capture", &mic]);
    let mut child = listen.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    while !stopped() {
        if let Some(status) = child.try_wait()? {
            return Err(format!("pw-loopback failed: {status}").into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.kill()?;
    child.wait()?;
    Ok(())
}

pub fn play_speaker_test(sound: &Path, volume_percent: u16) -> Result<()> {
    let volume = f64::from(volume_percent.min(100)) / 100.0;
    let target = output()?.name;
    let mut player = command::program("pw-play");
    player.args(["--target", &target, "--volume", &volume.to_string()]).arg(sound);
    finish(player.stdin(Stdio::null()).stdout(Stdio::null()).spawn()?)
}

pub fn play_haptics_test(gain_percent: u16) -> Result<()> {
    let target = output()?.name;
    let mut child = player(&target).arg("-").stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
    let wave: Vec<u8> = test_haptics(gain_percent).into_iter().flat_map(bytes).collect();
    let mut stdin = child.stdin.take().ok_or("no input")?;
    // Ends with the player, whether it takes everything or not.
    thread::spawn(move || stdin.write_all(&wave));
    finish(child)
}
