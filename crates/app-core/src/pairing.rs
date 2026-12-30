// SPDX-License-Identifier: AGPL-3.0-only
//! Pairs a new controller: vdsd hands Bluetooth back to BlueZ, bluetoothctl
//! pairs as one would by hand, and vdsd takes the controller over.

use crate::{Result, command};
use crate::vds::{BluetoothMode, Status};
use regex_lite::{Regex, RegexBuilder};
use serde::{Serialize, Serializer};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::process::{Child, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const PAIR_TIMEOUT: Duration = Duration::from_secs(30);
const QUIT_TIMEOUT: Duration = Duration::from_secs(2);
const SHOW_TIMEOUT: Duration = Duration::from_secs(5);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(20);
const CANCEL_CHECK: Duration = Duration::from_millis(100);
const SETTLE_TIMEOUT: Duration = Duration::from_secs(20);
/// bluetoothd restarts when the mode changes; its adapter takes a moment.
const ADAPTER_TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(500);
const DEFAULT_NAME: &str = "Wireless Controller";
const NOT_INSTALLED: &str = "bluetoothctl was not found. Install your distribution's BlueZ tools (bluez-utils or bluez), or pair the controller in your Bluetooth settings.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stage {
    ToNormal,
    Starting,
    Searching,
    Pairing,
    Trusting,
    Restoring,
    Attaching,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Paired { address: String, name: String },
    Cancelled,
    Failed(String),
}

impl Serialize for Outcome {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Paired { address, name } => json!({ "ok": true, "address": address, "name": name }),
            Self::Cancelled => json!({ "ok": false, "cancelled": true, "error": "Cancelled." }),
            Self::Failed(error) => json!({ "ok": false, "cancelled": false, "error": error }),
        }.serialize(serializer)
    }
}

fn failed(error: impl Into<String>) -> Outcome {
    Outcome::Failed(error.into())
}

struct Patterns {
    escapes: Regex,
    prompt: Regex,
    event: Regex,
    device: Regex,
    property: Regex,
    controller: Regex,
    no_adapter: Regex,
    paired: Regex,
    not_paired: Regex,
}

impl Patterns {
    fn new() -> Self {
        let regex = |pattern: &str| {
            RegexBuilder::new(pattern).case_insensitive(true).build().expect("a valid pattern")
        };
        Self {
            // bluetoothctl colours its output and redraws its prompt.
            escapes: regex(r"\x1b\[[0-9;?]*[A-Z]|[\x01\x02\r]"),
            prompt: regex(r"^\[[^\]]*\][#>]\s*"),
            event: regex(r"^\[(NEW|CHG|DEL)\]\s+"),
            device: regex(r"Device ([0-9A-F]{2}(?::[0-9A-F]{2}){5})(?: (.*))?$"),
            property: regex(r"^[A-Z]+:"),
            controller: regex("wireless controller|dualsense"),
            no_adapter: regex(r"No default controller available|org\.bluez\.Error\.NotReady"),
            paired: regex("Pairing successful|AlreadyExists"),
            not_paired: regex("Failed to pair|AuthenticationFailed|AuthenticationCanceled|ConnectionAttemptFailed|not available"),
        }
    }
}

/// The conversation with bluetoothctl.
pub struct Dialog {
    patterns: Patterns,
    pending: Vec<u8>,
    names: HashMap<String, String>,
    /// What BlueZ knew before.
    known: HashSet<String>,
    /// An old pairing being removed, and whether it is gone.
    removing: Option<(String, bool)>,
    target: String,
    stage: Stage,
    commands: String,
    outcome: Option<Outcome>,
}

impl Dialog {
    pub fn new() -> Self {
        Self {
            patterns: Patterns::new(),
            pending: Vec::new(),
            names: HashMap::new(),
            known: HashSet::new(),
            removing: None,
            target: String::new(),
            stage: Stage::Searching,
            commands: "power on\nagent NoInputNoOutput\ndefault-agent\ndevices\nscan on\n".into(),
            outcome: None,
        }
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// What to write next.
    pub fn take_commands(&mut self) -> String {
        std::mem::take(&mut self.commands)
    }

    pub fn take_outcome(&mut self) -> Option<Outcome> {
        self.outcome.take()
    }

    pub fn read(&mut self, output: &[u8]) {
        self.pending.extend_from_slice(output);
        while self.outcome.is_none()
            && let Some(end) = self.pending.iter().position(|byte| *byte == b'\n')
        {
            let line: Vec<u8> = self.pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = self.patterns.escapes.replace_all(&line, "");
            let line = self.patterns.prompt.replace(&line, "");
            self.line(line.trim());
        }
    }

    fn send(&mut self, command: &str) {
        self.commands += command;
        self.commands.push('\n');
    }

    fn line(&mut self, line: &str) {
        if self.patterns.no_adapter.is_match(line) {
            self.outcome = Some(failed("No Bluetooth adapter is available, or it is turned off."));
            return;
        }
        let event = self.patterns.event.captures(line);
        let rest = event.as_ref().map_or(line, |event| &line[event[0].len()..]);
        if let Some(device) = self.patterns.device.captures(rest) {
            let about = device.get(2).map_or("", |about| about.as_str().trim());
            self.device(event.as_ref().map(|event| &event[1]), device[1].to_uppercase(), about);
            return;
        }
        let lower = line.to_lowercase();
        if let Some((_, removed)) = &mut self.removing
            && lower.contains("device has been removed")
        {
            *removed = true;
        } else if self.stage == Stage::Pairing && self.patterns.paired.is_match(line) {
            self.send(&format!("trust {}", self.target));
            self.stage = Stage::Trusting;
        } else if self.stage == Stage::Pairing && self.patterns.not_paired.is_match(line) {
            let start = "failed to pair:";
            let reason = if lower.starts_with(start) { line[start.len()..].trim_start() } else { line };
            self.outcome = Some(failed(format!(
                "Pairing failed ({reason}). Put the controller back in pairing mode and try again."
            )));
        } else if self.stage == Stage::Trusting && lower.contains("trust succeeded") {
            let name = self.names.get(&self.target).map_or(DEFAULT_NAME, String::as_str).to_owned();
            self.outcome = Some(Outcome::Paired { address: self.target.clone(), name });
        }
    }

    /// From the list of known devices (without an event) or the search. Only
    /// a controller in pairing mode shows up in the search.
    fn device(&mut self, event: Option<&str>, address: String, about: &str) {
        let name = about.strip_prefix("Name:").map(str::trim).filter(|name| !name.is_empty());
        let name = name.or_else(|| Some(about).filter(|about| !about.is_empty() && !self.patterns.property.is_match(about)));
        if let Some(name) = name {
            self.names.insert(address.clone(), name.to_owned());
        }
        let Some(event) = event else {
            self.known.insert(address);
            return;
        };
        let removing = self.removing.as_mut().filter(|(removing, _)| *removing == address);
        if event.eq_ignore_ascii_case("DEL") {
            if let Some((_, removed)) = removing {
                *removed = true;
            }
            return;
        }
        let is_controller = self.names.get(&address).is_some_and(|name| self.patterns.controller.is_match(name));
        if self.stage != Stage::Searching || !is_controller {
            return;
        }
        match removing {
            Some((_, false)) => return,
            Some((_, true)) => {}
            // In pairing mode the controller has new keys: forget the old
            // ones, then wait until the search sees it again.
            None if self.known.contains(&address) => {
                self.send(&format!("remove {address}"));
                self.removing = Some((address, false));
                return;
            }
            None => {}
        }
        self.send("scan off");
        self.send(&format!("pair {address}"));
        self.target = address;
        self.stage = Stage::Pairing;
    }
}

impl Default for Dialog {
    fn default() -> Self {
        Self::new()
    }
}

fn start() -> io::Result<Child> {
    command::program("bluetoothctl").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
}

fn start_error(error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        NOT_INSTALLED.into()
    } else {
        format!("bluetoothctl failed: {error}")
    }
}

/// Pairs with bluetoothctl.
pub fn pair(cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(Stage)) -> Outcome {
    let mut child = match start() {
        Ok(child) => child,
        Err(error) => return failed(start_error(&error)),
    };
    let (sender, output) = channel();
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|stream| Box::new(stream) as _),
        child.stderr.take().map(|stream| Box::new(stream) as _),
    ];
    for mut stream in streams.into_iter().flatten() {
        let sender = sender.clone();
        thread::spawn(move || {
            let mut chunk = [0; 4_096];
            while let Ok(size @ 1..) = stream.read(&mut chunk) {
                if sender.send(chunk[..size].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    drop(sender);
    let mut stdin = child.stdin.take();
    let mut write = |text: &str| {
        // When bluetoothctl is gone, its output ends too.
        let _ = stdin.as_mut().map(|stdin| stdin.write_all(text.as_bytes()));
    };

    progress(Stage::Starting);
    let mut dialog = Dialog::new();
    let mut stage = Stage::Starting;
    let mut deadline = Instant::now() + SEARCH_TIMEOUT;
    let outcome = loop {
        write(&dialog.take_commands());
        if dialog.stage() != stage {
            stage = dialog.stage();
            progress(stage);
            if stage == Stage::Pairing {
                deadline = Instant::now() + PAIR_TIMEOUT;
            }
        }
        if let Some(outcome) = dialog.take_outcome() {
            break outcome;
        }
        if cancelled() {
            break Outcome::Cancelled;
        }
        if Instant::now() >= deadline {
            break failed(if stage == Stage::Searching {
                "No controller found. Hold PS and Create until the light bar flashes quickly, then try again."
            } else {
                "Pairing timed out. Put the controller back in pairing mode and try again."
            });
        }
        match output.recv_timeout(CANCEL_CHECK) {
            Ok(output) => dialog.read(&output),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break failed("bluetoothctl stopped unexpectedly."),
        }
    };
    write("scan off\nquit\n");
    drop(stdin);
    thread::spawn(move || {
        let deadline = Instant::now() + QUIT_TIMEOUT;
        while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(CANCEL_CHECK);
        }
        let _ = child.kill();
        let _ = child.wait();
    });
    outcome
}

/// Whether the Bluetooth adapter is there and on; `None` without bluetoothctl.
pub fn adapter_ready() -> Option<bool> {
    // It waits as long as bluetoothd is not there.
    match command::output(command::program("bluetoothctl").arg("show"), SHOW_TIMEOUT) {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            Some(text.lines().any(|line| line.trim() == "Powered: yes"))
        }
        Err(error) => (error.kind() != io::ErrorKind::NotFound).then_some(false),
    }
}

/// Removes a controller from the system's Bluetooth.
pub fn forget(address: &str) -> std::result::Result<(), String> {
    let output = command::output(command::program("bluetoothctl").args(["remove", address]), REMOVE_TIMEOUT);
    let output = output.map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "bluetoothctl was not found. Remove the controller in your Bluetooth settings.".into(),
        _ => format!("bluetoothctl failed: {error}"),
    })?;
    let text = String::from_utf8_lossy(&output.stdout);
    let lower = text.to_lowercase();
    if output.status.success() || lower.contains("has been removed") || lower.contains("not available") {
        return Ok(());
    }
    let last = text.trim().lines().next_back();
    Err(last.unwrap_or("bluetoothctl could not remove the controller.").into())
}

/// The world outside of [`pair_new`].
pub trait Steps {
    fn status(&mut self) -> Status;
    fn set_mode(&mut self, mode: BluetoothMode) -> Result<Status>;
    fn adapter_ready(&mut self) -> Option<bool>;
    fn pair(&mut self) -> Outcome;
    fn attach(&mut self, address: &str) -> Result<Status>;
    fn progress(&mut self, stage: Stage);
    fn sleep(&mut self, time: Duration);
}

fn settle(steps: &mut dyn Steps) {
    let mut waited = Duration::ZERO;
    while waited < SETTLE_TIMEOUT && steps.status().bluetooth.is_some_and(|bluetooth| bluetooth.switching) {
        steps.sleep(POLL);
        waited += POLL;
    }
}

fn pair_when_ready(steps: &mut dyn Steps) -> Outcome {
    let mut waited = Duration::ZERO;
    // Without bluetoothctl, pairing says so itself.
    while steps.adapter_ready() == Some(false) {
        if waited >= ADAPTER_TIMEOUT {
            return failed("The Bluetooth adapter did not come back after switching to Normal mode. Check that Bluetooth is on, then try again.");
        }
        steps.sleep(POLL);
        waited += POLL;
    }
    steps.pair()
}

/// The whole way from vdsd's mode and back, also after a failure.
pub fn pair_new(steps: &mut dyn Steps) -> Result<(Outcome, Status)> {
    let switch = steps.status().bluetooth.is_some_and(|bluetooth| bluetooth.mode == BluetoothMode::Vds);
    if switch {
        steps.progress(Stage::ToNormal);
        steps.set_mode(BluetoothMode::Normal)?;
        settle(steps);
    }
    let outcome = pair_when_ready(steps);
    if switch {
        steps.progress(Stage::Restoring);
        steps.set_mode(BluetoothMode::Vds)?;
        settle(steps);
    }
    let status = if let Outcome::Paired { address, .. } = &outcome {
        steps.progress(Stage::Attaching);
        steps.attach(address)?
    } else {
        steps.status()
    };
    Ok((outcome, status))
}
