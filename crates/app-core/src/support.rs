// SPDX-License-Identifier: AGPL-3.0-only
//! The text that belongs in a bug report, without what identifies the user.

use crate::js;
use crate::time::iso;
use crate::vds::{BluetoothMode, DaemonLog, Status};
use serde_json::Value;

const LOG_LINES: usize = 80;

pub struct Report<'a> {
    pub app_version: &'a str,
    /// What shows the interface, and its version.
    pub webview: (&'a str, &'a str),
    pub platform: &'a str,
    pub arch: &'a str,
    pub os_name: &'a str,
    pub kernel: &'a str,
    pub install_type: &'a str,
    pub vdsd_version: Option<&'a str>,
    pub driver: Option<&'a str>,
    pub snapshot: &'a Value,
    pub vds: Option<&'a Status>,
    pub daemon_log: Option<&'a DaemonLog>,
    pub home: &'a str,
    pub now: u64,
}

/// Hides the half of Bluetooth addresses that tells devices apart.
pub fn mask_addresses(text: &str) -> String {
    const LENGTH: usize = 17;
    let bytes = text.as_bytes();
    let is_hex = |index: usize| bytes.get(index).is_some_and(u8::is_ascii_hexdigit);
    let is_address = |start: usize| {
        let separator = bytes.get(start + 2).copied().unwrap_or(0);
        matches!(separator, b':' | b'_' | b'-')
            && (start == 0 || !is_hex(start - 1))
            && !is_hex(start + LENGTH)
            && (0..LENGTH).all(|index| match index % 3 {
                2 => bytes.get(start + index) == Some(&separator),
                _ => is_hex(start + index),
            })
    };
    let mut masked = String::new();
    let mut rest = 0;
    let mut start = 0;
    while start + LENGTH <= bytes.len() {
        if is_address(start) {
            let separator = char::from(bytes[start + 2]);
            masked += &text[rest..start + 8];
            masked += &format!("{separator}xx{separator}xx{separator}xx");
            start += LENGTH;
            rest = start;
        } else {
            start += 1;
        }
    }
    masked + &text[rest..]
}

struct Lines(Vec<String>);

impl Lines {
    fn row(&mut self, label: &str, value: impl AsRef<str>) {
        let value = value.as_ref();
        self.0.push(format!("{label}: {}", if value.is_empty() { "--" } else { value }));
    }

    fn section(&mut self, title: &str) {
        self.0.extend([String::new(), format!("[{title}]")]);
    }
}

fn on_off(value: &Value) -> &'static str {
    if *value == true { "on" } else { "off" }
}

fn text(value: &Value) -> String {
    if value.is_null() { String::new() } else { js::string(Some(value)) }
}

impl Report<'_> {
    pub fn text(&self) -> String {
        let mut lines = Lines(vec!["### OpenDS5 support report".into(), String::new(), "```".into()]);
        lines.row("Created", iso(self.now));
        lines.row("OpenDS5", self.app_version);
        lines.row(self.webview.0, self.webview.1);
        lines.row("OS", format!("{} ({} {}, kernel {})", self.os_name, self.platform, self.arch, self.kernel));
        lines.row("Install", self.install_type);
        lines.row("vdsd", self.vdsd_version.unwrap_or_default());
        lines.row("Driver", self.driver.unwrap_or_default());

        let Self { snapshot, .. } = self;
        lines.section("Bridge");
        lines.row("State", text(&snapshot["state"]));
        lines.row("Message", text(&snapshot["message"]));
        lines.row("Protocol", text(&snapshot["diagnostics"]["protocolVersion"]));
        lines.row("Last error", text(&snapshot["diagnostics"]["lastError"]));

        lines.section("Controller");
        let status = &snapshot["status"];
        if status.is_null() {
            lines.0.push("(no status)".into());
        } else {
            lines.row("Connected", text(&status["controllerConnected"]));
            lines.row("Type", text(&status["controllerType"]));
            lines.row("Firmware", text(&status["firmwareVersion"]));
            let battery = &status["batteryPercent"];
            lines.row("Battery", if battery.is_null() { String::new() } else { format!("{}%", text(battery)) });
            lines.row("Power", match status["rawPowerState"].as_u64() {
                Some(0) => "discharging".into(),
                Some(1) => "charging".into(),
                Some(2) => "charged".into(),
                other => format!("0x{:x}", other.unwrap_or(0)),
            });
            lines.row("Mode", text(&status["hostPersonaMode"]));
        }

        lines.section("Settings");
        let settings = &snapshot["settings"];
        let selected = &settings["selectedControllerProfileId"];
        let profile = settings["controllerProfiles"].as_array().into_iter().flatten()
            .find(|profile| profile["id"] == *selected).map_or(selected, |profile| &profile["name"]);
        lines.row("Profile", text(profile));
        lines.row("Controller mode", text(&settings["hostPersonaMode"]));
        lines.row("HD haptics", format!("{}, {}%", on_off(&settings["hapticsEnabled"]), text(&settings["hapticsGainPercent"])));
        let automatic = settings["hapticsBufferAuto"] == true;
        lines.row("Audio buffer", if automatic { "auto".into() } else { text(&settings["hapticsBufferLength"]) });
        lines.row("Speaker", format!(
            "{}, {}%, boost {} dB",
            on_off(&settings["speakerEnabled"]), text(&settings["speakerVolumePercent"]), text(&settings["speakerBoostDb"]),
        ));
        let muted = if settings["micMuted"] == true { ", muted" } else { "" };
        lines.row("Microphone", format!("{}{muted}", on_off(&settings["duplexMicEnabled"])));
        lines.row("Adaptive triggers", text(&settings["adaptiveTriggersEnabled"]));
        lines.row("Polling rate", text(&settings["pollingRateMode"]));
        let idle = settings["idleDisconnectEnabled"] == true;
        let minutes = format!("{} min", text(&settings["idleDisconnectTimeoutMinutes"]));
        lines.row("Idle disconnect", if idle { &minutes } else { "off" });

        if let Some(vds) = self.vds {
            self.vds_lines(vds, &mut lines);
        }
        if let Some(log) = self.daemon_log {
            lines.section(&format!("vdsd log, last {LOG_LINES} lines"));
            if log.available {
                lines.0.extend_from_slice(&log.lines[log.lines.len().saturating_sub(LOG_LINES)..]);
            } else {
                let error = if log.error.is_empty() { "unknown" } else { &log.error };
                lines.0.push(format!("(unavailable: {error})"));
            }
        }
        lines.0.extend(["```".into(), String::new()]);
        let report = mask_addresses(&lines.0.join("\n"));
        if self.home.len() > 1 { report.replace(self.home, "~") } else { report }
    }

    fn vds_lines(&self, vds: &Status, lines: &mut Lines) {
        lines.section("vdsd");
        lines.row("Available", vds.available.to_string());
        if !vds.error.is_empty() {
            lines.row("Error", &vds.error);
        }
        if let Some(bluetooth) = &vds.bluetooth {
            let mode = if bluetooth.mode == BluetoothMode::Normal { "normal" } else { "vds" };
            let listening = if bluetooth.listening { ", listening" } else { "" };
            let auto = if bluetooth.auto { ", auto" } else { "" };
            lines.row("Bluetooth mode", format!("{mode}{listening}{auto}"));
        }
        for controller in &vds.controllers {
            let connection = match (controller.connected, controller.online) {
                (true, _) => "connected",
                (_, true) => "online",
                _ => "offline",
            };
            let registered = if controller.registered { "registered" } else { "not registered" };
            let parts = [&controller.address, &controller.name, connection, registered];
            let parts: Vec<_> = parts.into_iter().filter(|part| !part.is_empty()).collect();
            lines.row("Controller", parts.join(", "));
        }
    }
}
