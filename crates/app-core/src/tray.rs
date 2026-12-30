// SPDX-License-Identifier: AGPL-3.0-only
//! What the tray icon shows.

use crate::battery::format_time_left;
use crate::settings::is_game_settings_id;
use serde::Serialize;
use serde_json::{Value, json};

/// The battery icon's width and height.
pub const ICON_SIZE: usize = 32;

const PERSONAS: [(&str, &str); 3] =
    [("dualsense", "DualSense"), ("ds4", "DualShock 4"), ("xbox", "Xbox 360")];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Action {
    Open,
    Quit,
    /// A change of the bridge, by the name the interface uses for it.
    Bridge(&'static str, Vec<Value>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Mark {
    None,
    /// One of several choices.
    Radio(bool),
    Check(bool),
}

/// An entry of the menu; a line without a label separates.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Entry {
    pub label: String,
    pub enabled: bool,
    pub mark: Mark,
    pub action: Option<Action>,
    pub children: Vec<Entry>,
}

impl Entry {
    fn new(label: impl Into<String>, enabled: bool) -> Self {
        Self { label: label.into(), enabled, mark: Mark::None, action: None, children: vec![] }
    }

    fn does(self, action: Action) -> Self {
        Self { action: Some(action), ..self }
    }
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn is_game_profile(id: &Value) -> bool {
    id.as_str().is_some_and(is_game_settings_id)
}

fn controller_name(status: &Value) -> &'static str {
    match status["controllerType"].as_str() {
        Some("dualsense") => "DualSense",
        Some("dualsense-edge") => "DualSense Edge",
        _ => "Controller",
    }
}

fn time_left(snapshot: &Value) -> Option<String> {
    Some(format_time_left(snapshot["batteryMinutesLeft"].as_u64()? as u32))
}

fn status_line(snapshot: &Value) -> String {
    let status = &snapshot["status"];
    if snapshot["state"] != "connected" {
        return "Bridge not detected".into();
    }
    if status["controllerConnected"] != true {
        return "Controller not connected".into();
    }
    let name = controller_name(status);
    let Some(percent) = status["batteryPercent"].as_u64() else { return name.into() };
    let detail = match status["rawPowerState"].as_u64() {
        Some(1) => ", charging".into(),
        Some(2) => ", charged".into(),
        _ => time_left(snapshot).map(|time| format!(", {time} left")).unwrap_or_default(),
    };
    format!("{name} — {percent}%{detail}")
}

pub fn tooltip(snapshot: &Value) -> String {
    let status = &snapshot["status"];
    if status["controllerConnected"] != true {
        return "OpenDS5".into();
    }
    let name = controller_name(status);
    let Some(percent) = status["batteryPercent"].as_u64() else { return name.into() };
    let left = time_left(snapshot).map(|time| format!(" ({time} left)")).unwrap_or_default();
    format!("{name} — {percent}%{left}")
}

/// `vdsd` tells vdsd from a Pico, which has no switch for the microphone.
pub fn menu(snapshot: &Value, vdsd: bool) -> Vec<Entry> {
    let (settings, status) = (&snapshot["settings"], &snapshot["status"]);
    let bridge = snapshot["state"] == "connected";
    let controller = bridge && status["controllerConnected"] == true;

    let selected = &settings["selectedControllerProfileId"];
    // Those of games are only listed while selected.
    let profiles = list(&settings["controllerProfiles"]).filter(|profile| {
        !is_game_profile(&profile["id"]) || profile["id"] == *selected
    });
    let profiles: Vec<_> = profiles.map(|profile| {
        let id = &profile["id"];
        let game = if is_game_profile(id) { " (game)" } else { "" };
        let name = profile["name"].as_str().unwrap_or_default();
        Entry {
            mark: Mark::Radio(id == selected),
            ..Entry::new(format!("{name}{game}"), true)
        }.does(Action::Bridge("selectControllerProfile", vec![id.clone()]))
    }).collect();

    let current = &settings["hostPersonaMode"];
    let supported = &status["supportedHostPersonaModes"];
    let is_supported = |mode: &str| {
        if supported.is_null() { mode == "dualsense" } else { list(supported).any(|supported| supported == mode) }
    };
    let personas = PERSONAS.into_iter().filter(|(mode, _)| is_supported(mode) || current == mode);
    let personas: Vec<_> = personas.map(|(mode, label)| Entry {
        mark: Mark::Radio(current == mode),
        ..Entry::new(label, bridge && snapshot["personaTransition"].is_null())
    }.does(Action::Bridge("setHostPersonaMode", vec![mode.into()]))).collect();

    let microphone = settings["duplexMicEnabled"] == true && !(vdsd && settings["micMuted"] == true);
    let can_sleep = controller && status["firmwareFlags"]["sleepControllerControl"] == true;

    let mut menu = vec![
        Entry::new(status_line(snapshot), false),
        Entry::new("", false),
        Entry { children: profiles.clone(), ..Entry::new("Profile", !profiles.is_empty()) },
    ];
    if personas.len() > 1 {
        menu.push(Entry { children: personas, ..Entry::new("Controller Mode", bridge) });
    }
    menu.extend([
        Entry { mark: Mark::Check(microphone), ..Entry::new("Microphone", controller) }
            .does(Action::Bridge("setDuplexMicEnabled", vec![json!(!microphone)])),
        Entry::new("Turn Off Controller", can_sleep).does(Action::Bridge("sleepController", vec![])),
        Entry::new("", false),
        Entry::new("Open OpenDS5", true).does(Action::Open),
        Entry::new("Quit", true).does(Action::Quit),
    ]);
    menu
}

/// What the battery icon shows, if the user wants one.
pub fn battery(snapshot: &Value) -> Option<(u8, bool)> {
    let status = &snapshot["status"];
    let wanted = snapshot["settings"]["showBatteryPercentTrayIcon"] == true && status["controllerConnected"] == true;
    let percent = status["batteryPercent"].as_u64().filter(|_| wanted)?;
    Some((percent.min(100) as u8, matches!(status["rawPowerState"].as_u64(), Some(1 | 2))))
}

type Color = [u8; 4];

/// Rows and columns of pixels.
struct Canvas(Vec<Color>);

impl Canvas {
    fn fill(&mut self, x: usize, y: usize, width: usize, height: usize, color: Color) {
        for row in y..(y + height).min(ICON_SIZE) {
            for column in x..(x + width).min(ICON_SIZE) {
                self.0[row * ICON_SIZE + column] = color;
            }
        }
    }

    /// A digit of seven segments.
    fn digit(&mut self, digit: u8, x: usize, y: usize, (width, height): (usize, usize), line: usize, color: Color) {
        let segments = match digit {
            b'0' => "abcdef",
            b'1' => "bc",
            b'2' => "abdeg",
            b'3' => "abcdg",
            b'4' => "bcfg",
            b'5' => "acdfg",
            b'6' => "acdefg",
            b'7' => "abc",
            b'8' => "abcdefg",
            _ => "abcdfg",
        };
        let middle = (height - line) / 2;
        let lower = height - middle - 2 * line;
        for segment in segments.bytes() {
            let (x, y, width, height) = match segment {
                b'a' => (x + line, y, width - 2 * line, line),
                b'b' => (x + width - line, y + line, line, middle - line),
                b'c' => (x + width - line, y + middle + line, line, lower),
                b'd' => (x + line, y + height - line, width - 2 * line, line),
                b'e' => (x, y + middle + line, line, lower),
                b'f' => (x, y + line, line, middle - line),
                _ => (x + line, y + middle, width - 2 * line, line),
            };
            self.fill(x, y, width, height, color);
        }
    }

    fn number(&mut self, text: &str, color: Color, offset: usize) {
        let (width, height, line, gap) = match text.len() {
            1 => (14, 24, 3, 0),
            2 => (12, 24, 3, 2),
            _ => (9, 22, 2, 1),
        };
        let whole = text.len() * width + (text.len() - 1) * gap;
        let (x, y) = ((ICON_SIZE - whole) / 2 + offset, (ICON_SIZE - height) / 2 + offset);
        for (index, digit) in text.bytes().enumerate() {
            self.digit(digit, x + index * (width + gap), y, (width, height), line, color);
        }
    }
}

/// The percentage as an RGBA image, for a dark or a light taskbar.
pub fn battery_icon(percent: u8, charging: bool, light: bool) -> Vec<u8> {
    let (shadow, discharging, charged) = if light {
        ([255, 255, 255, 200], [28, 32, 38, 255], [0, 128, 64, 255])
    } else {
        ([0, 0, 0, 180], [245, 248, 255, 255], [57, 215, 125, 255])
    };
    let mut canvas = Canvas(vec![[0; 4]; ICON_SIZE * ICON_SIZE]);
    let text = percent.to_string();
    canvas.number(&text, shadow, 1);
    canvas.number(&text, if charging { charged } else { discharging }, 0);
    canvas.0.concat()
}

/// Makes the white app icon visible on a light taskbar: what is grey becomes
/// dark, as opaque as it was bright.
pub fn darken(rgba: &mut [u8]) {
    const SHADE: u8 = 30;
    const COLORED: u8 = 48;
    for [red, green, blue, alpha] in rgba.as_chunks_mut::<4>().0 {
        let color = [*red, *green, *blue];
        let spread = color.iter().max().unwrap_or(&0) - color.iter().min().unwrap_or(&0);
        if spread < COLORED {
            let brightness = color.iter().map(|part| f64::from(*part)).sum::<f64>() / 3.0;
            *alpha = (f64::from(*alpha) * brightness / 255.0).round() as u8;
            [*red, *green, *blue] = [SHADE; 3];
        }
    }
}
