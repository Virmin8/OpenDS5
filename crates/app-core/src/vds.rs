// SPDX-License-Identifier: AGPL-3.0-only
//! vdsd's control socket: one JSON request per connection, answered in JSON
//! lines. Also carries the companion protocol of the Pico bridge.

use crate::bridge::Transport;
use crate::protocol::{Report, report_id};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const COMPANION_TIMEOUT: Duration = Duration::from_millis(1_500);
const NO_REPLY: &str = "vdsd closed the control connection without a reply.";
const IDLE_SECONDS: (f64, f64) = (10.0, 3_600.0);
const DEFAULT_IDLE_SECONDS: f64 = 120.0;
const LOG_LINES: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BluetoothMode {
    /// vdsd owns the controllers' Bluetooth.
    #[default]
    Vds,
    /// BlueZ's input plugin is on.
    Normal,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bluetooth {
    pub mode: BluetoothMode,
    pub switching: bool,
    /// vdsd waits for controllers.
    pub listening: bool,
    pub auto: bool,
    pub idle_seconds: f64,
    pub last_error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Controller {
    pub address: String,
    pub name: String,
    pub paired: bool,
    /// Connected to the system's Bluetooth.
    pub online: bool,
    /// Known to vdsd.
    pub registered: bool,
    /// vdsd made a virtual USB controller of it.
    pub connected: bool,
    pub path: String,
    pub profile: String,
    pub ports: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub available: bool,
    pub error: String,
    /// What to do when vdsd refuses the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_hint: Option<String>,
    /// `None` when vdsd cannot change the mode.
    pub bluetooth: Option<Bluetooth>,
    pub controllers: Vec<Controller>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonLog {
    pub available: bool,
    pub error: String,
    pub trace_input: bool,
    pub trace_output: bool,
    pub lines: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TraceScope {
    Input,
    Output,
}

macro_rules! audio_port {
    ($($field:ident: $type:ty = $default:expr,)*) => {
        /// How the audio of one controller gets there.
        #[derive(Clone, Debug, PartialEq, Serialize)]
        #[serde(rename_all = "camelCase")]
        pub struct AudioPort { $(pub $field: $type,)* }

        impl AudioPort {
            fn parse(port: &Value) -> Self {
                Self { $($field: <$type>::read(&port[stringify!($field)]).unwrap_or($default),)* }
            }
        }
    };
}

/// A field that may be missing from an older vdsd.
trait Field: Sized {
    fn read(value: &Value) -> Option<Self>;
}

impl Field for bool {
    fn read(value: &Value) -> Option<Self> {
        value.as_bool()
    }
}

impl Field for f64 {
    fn read(value: &Value) -> Option<Self> {
        value.as_f64()
    }
}

impl Field for String {
    fn read(value: &Value) -> Option<Self> {
        value.as_str().map(str::to_owned)
    }
}

audio_port! {
    path: String = String::new(),
    streaming: bool = false,
    buffer_length: f64 = 0.0,
    buffer_ms: f64 = 0.0,
    window_seconds: f64 = 0.0,
    packets_per_second: f64 = 0.0,
    max_gap_ms: f64 = 0.0,
    late: f64 = 0.0,
    refills: f64 = 0.0,
    packets_total: f64 = 0.0,
    late_total: f64 = 0.0,
    refills_total: f64 = 0.0,
    queue_depth: f64 = 0.0,
    queue_dropped_total: f64 = 0.0,
    trims_total: f64 = 0.0,
    haptics_only: bool = false,
    haptics_only_total: f64 = 0.0,
    packet_mode: String = String::new(),
    mic_open: bool = false,
    mic_packets_per_second: f64 = 0.0,
    mic_packets_total: f64 = 0.0,
    // -1: not yet.
    mic_startup_ms: f64 = -1.0,
    mic_first_sound_ms: f64 = -1.0,
    mic_while_closed_total: f64 = 0.0,
    blocked_total: f64 = 0.0,
    buffer_auto: bool = false,
    headphones: bool = false,
    speaker_mono: bool = false,
    speaker_boost_db: f64 = 0.0,
    speaker_limiting_db: f64 = 0.0,
    speaker_limiting_max_db: f64 = 0.0,
    speaker_volume_percent: f64 = 0.0,
    haptics_gain_percent: f64 = 0.0,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AudioStats {
    pub available: bool,
    pub error: String,
    pub ports: Vec<AudioPort>,
}

/// vdsd, by its socket.
#[derive(Clone, Debug)]
pub struct Vds {
    pub socket: String,
}

impl Default for Vds {
    fn default() -> Self {
        let default = if cfg!(windows) { r"\\.\pipe\vdsd" } else { "/run/vdsd.sock" };
        Self::at(std::env::var("VDSD_SOCKET").unwrap_or_else(|_| default.into()))
    }
}

/// Sends a line and reads until vdsd hangs up.
#[cfg(unix)]
fn exchange(socket: &str, line: &str, timeout: Duration) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut stream = std::os::unix::net::UnixStream::connect(socket)?;
    stream.set_write_timeout(Some(timeout))?;
    stream.write_all(line.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut reply = Vec::new();
    let mut chunk = [0; 16_384];
    loop {
        let left = deadline.checked_duration_since(Instant::now()).filter(|left| !left.is_zero());
        stream.set_read_timeout(Some(left.ok_or(io::ErrorKind::TimedOut)?))?;
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(reply),
            Ok(size) => reply.extend_from_slice(&chunk[..size]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(windows)]
fn exchange(socket: &str, line: &str, timeout: Duration) -> io::Result<Vec<u8>> {
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_BROKEN_PIPE: i32 = 109;
    let deadline = Instant::now() + timeout;
    let mut pipe = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(socket) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => break result?,
        }
    };
    pipe.write_all(line.as_bytes())?;
    // Reads of a pipe have no timeout; a thread can be left behind.
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reply = Vec::new();
        let result = match pipe.read_to_end(&mut reply) {
            Err(error) if error.raw_os_error() != Some(ERROR_BROKEN_PIPE) => Err(error),
            _ => Ok(reply),
        };
        let _ = sender.send(result);
    });
    let left = deadline.saturating_duration_since(Instant::now());
    receiver.recv_timeout(left).unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

fn ask(socket: &str, request: &Value, timeout: Duration) -> Result<Vec<Value>> {
    let reply = exchange(socket, &format!("{request}\n"), timeout).map_err(|error| -> Error {
        match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "vdsd control request timed out.".into(),
            _ => error.into(),
        }
    })?;
    let reply = String::from_utf8_lossy(&reply);
    let lines = reply.lines().map(str::trim).filter(|line| !line.is_empty());
    let lines: Vec<Value> = lines.map(serde_json::from_str).collect::<serde_json::Result<_>>()?;
    match lines.as_slice() {
        [only] if only["OK"] == false => {
            let error = only["error"].as_str().filter(|error| !error.is_empty());
            Err(error.unwrap_or("vdsd rejected the request.").into())
        }
        _ => Ok(lines),
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn is_too_old(error: &Error) -> bool {
    error.to_string().contains("unknown command")
}

/// Only members of the group `vds` may use the socket. A user who was just
/// added has to log in again.
pub fn group_hint(groups: &str, user: &str, session_groups: &[u32]) -> &'static str {
    let vds = groups.lines().map(|line| line.split(':').collect::<Vec<_>>()).find(|fields| fields[0] == "vds");
    let field = |index: usize| vds.as_ref().and_then(|fields| fields.get(index)).copied().unwrap_or_default();
    let member = field(3).split(',').any(|member| member.trim() == user);
    let in_session = field(2).trim().parse().is_ok_and(|group| session_groups.contains(&group));
    if member && !in_session {
        "You were added to the vds group after logging in. Log out and back in to finish setting up OpenDS5."
    } else {
        "Your user is not allowed to use vdsd. Add it to the vds group with \"sudo usermod -aG vds $USER\", then log out and back in."
    }
}

#[cfg(unix)]
fn access_hint() -> String {
    let groups = std::fs::read_to_string("/etc/group").unwrap_or_default();
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let session_groups: Vec<u32> = status.lines().filter_map(|line| line.strip_prefix("Groups:"))
        .flat_map(str::split_whitespace).filter_map(|group| group.parse().ok()).collect();
    group_hint(&groups, &std::env::var("USER").unwrap_or_default(), &session_groups).into()
}

#[cfg(windows)]
fn access_hint() -> String {
    "Windows did not let OpenDS5 open the vdsd pipe. Reinstall OpenDS5 to update vdsd.".into()
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn explain(error: Error, what: &str) -> String {
    if is_too_old(&error) {
        format!("This vdsd is too old for {what}; install the updated vdsd.")
    } else {
        error.to_string()
    }
}

impl Vds {
    pub fn at(socket: impl Into<String>) -> Self {
        Self { socket: socket.into() }
    }

    pub fn socket(&self) -> &str {
        &self.socket
    }

    fn ask(&self, request: &Value) -> Result<Value> {
        let reply = ask(&self.socket, request, CONTROL_TIMEOUT)?;
        reply.into_iter().next().ok_or_else(|| NO_REPLY.into())
    }

    fn bluetooth(&self) -> Result<Option<Bluetooth>> {
        // Only BlueZ has these modes.
        if cfg!(windows) {
            return Ok(None);
        }
        let reply = match self.ask(&json!({ "command": "bluetooth", "op": "get" })) {
            Err(error) if is_too_old(&error) => return Ok(None),
            reply => reply?,
        };
        Ok(Some(Bluetooth {
            mode: if reply["mode"] == "normal" { BluetoothMode::Normal } else { BluetoothMode::Vds },
            switching: reply["switching"] == true,
            listening: reply["listening"] == true,
            auto: reply["auto"] == true,
            idle_seconds: reply["idle_seconds"].as_f64().unwrap_or(DEFAULT_IDLE_SECONDS),
            last_error: text(&reply["last_error"]),
        }))
    }

    fn try_status(&self) -> Result<Status> {
        let bluetooth = self.bluetooth()?;
        let registered = ask(&self.socket, &json!({ "command": "list" }), CONTROL_TIMEOUT)?;
        let targets = ask(&self.socket, &json!({ "command": "list-targets" }), CONTROL_TIMEOUT)?;
        let mut controllers = BTreeMap::new();
        let mut each = |list: &[Value], update: &dyn Fn(&mut Controller, &Value)| {
            for item in list {
                let address = text(&item["address"]);
                if !address.is_empty() {
                    let new = || Controller { address: address.clone(), ..Controller::default() };
                    update(controllers.entry(address.clone()).or_insert_with(new), item);
                }
            }
        };
        each(&targets, &|controller, target| {
            controller.name = text(&target["name"]);
            controller.paired = true;
            controller.online = target["online"] == true;
            controller.registered = target["registered"] == true;
        });
        each(&registered, &|controller, item| {
            controller.registered = true;
            controller.connected = item["connected"] == true;
            controller.path = text(&item["path"]);
            controller.profile = text(&item["profile"]);
            controller.ports = item["ports"].as_array().into_iter().flatten().filter_map(Value::as_u64).collect();
        });
        Ok(Status {
            available: true,
            bluetooth,
            controllers: controllers.into_values().collect(),
            ..Status::default()
        })
    }

    pub fn status(&self) -> Status {
        self.try_status().unwrap_or_else(|error| {
            let denied = error.downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::PermissionDenied);
            Status {
                error: error.to_string(),
                access_hint: denied.then(access_hint),
                ..Status::default()
            }
        })
    }

    pub fn attach(&self, address: &str) -> Result<Status> {
        self.ask(&json!({ "command": "attach", "address": address, "profile": "", "ports": [] }))?;
        Ok(self.status())
    }

    pub fn detach(&self, address: &str) -> Result<Status> {
        self.ask(&json!({ "command": "detach", "address": address }))?;
        Ok(self.status())
    }

    pub fn set_bluetooth_mode(&self, mode: BluetoothMode) -> Result<Status> {
        self.ask(&json!({ "command": "bluetooth", "op": "set", "mode": mode }))?;
        Ok(self.status())
    }

    pub fn set_bluetooth_auto(&self, enabled: bool, idle_seconds: f64) -> Result<Status> {
        let seconds = crate::js::round(idle_seconds.clamp(IDLE_SECONDS.0, IDLE_SECONDS.1));
        self.ask(&json!({
            "command": "bluetooth", "op": "set", "auto": on_off(enabled), "idle_seconds": seconds.to_string(),
        }))?;
        Ok(self.status())
    }

    /// vdsd's version; `None` when it does not answer or is too old to say.
    pub fn version(&self) -> Option<String> {
        let reply = self.ask(&json!({ "command": "version" })).ok()?;
        reply["version"].as_str().filter(|version| !version.is_empty()).map(str::to_owned)
    }

    /// Also starts vdsd's next period of measuring.
    pub fn audio_stats(&self) -> AudioStats {
        match self.ask(&json!({ "command": "audio" })) {
            Ok(reply) => {
                let ports = reply["ports"].as_array().into_iter().flatten();
                let ports = ports.filter(|port| port.is_object()).map(AudioPort::parse).collect();
                AudioStats { available: true, error: String::new(), ports }
            }
            Err(error) => AudioStats { available: false, error: explain(error, "audio stats"), ports: vec![] },
        }
    }

    fn read_log(&self, request: &Value) -> DaemonLog {
        match self.ask(request) {
            Ok(reply) => DaemonLog {
                available: true,
                error: String::new(),
                trace_input: reply["trace_input"] == true,
                trace_output: reply["trace_output"] == true,
                lines: reply["lines"].as_array().into_iter().flatten()
                    .filter_map(|line| line.as_str().map(str::to_owned)).collect(),
            },
            Err(error) => DaemonLog { error: explain(error, "log access"), ..DaemonLog::default() },
        }
    }

    /// The end of vdsd's log.
    pub fn daemon_log(&self, lines: usize) -> DaemonLog {
        self.read_log(&json!({ "command": "log", "lines": lines.to_string() }))
    }

    pub fn set_trace(&self, scope: TraceScope, enabled: bool) -> DaemonLog {
        self.read_log(&json!({
            "command": "log", "lines": LOG_LINES.to_string(), "trace": on_off(enabled), "scope": scope,
        }))
    }
}

/// The companion protocol over vdsd's socket.
pub struct VdsTransport {
    socket: String,
}

impl VdsTransport {
    pub fn open(socket: impl Into<String>) -> Result<Self> {
        let mut transport = Self { socket: socket.into() };
        transport.get(report_id::STATUS)?;
        Ok(transport)
    }

    fn request(&self, request: &Value) -> Result<Value> {
        let reply = ask(&self.socket, request, COMPANION_TIMEOUT)?.into_iter().next().ok_or(NO_REPLY)?;
        if reply["OK"] == true { Ok(reply) } else { Err("vdsd rejected the companion request.".into()) }
    }
}

impl Transport for VdsTransport {
    fn path(&self) -> &str {
        &self.socket
    }

    fn get(&mut self, report_id: u8) -> Result<Vec<u8>> {
        let reply = self.request(&json!({ "command": "companion", "op": "get", "report_id": [report_id] }))?;
        Vec::deserialize(&reply["report"]).map_err(|_| "vdsd did not return a companion report.".into())
    }

    fn send(&mut self, report: &Report) -> Result<()> {
        self.request(&json!({ "command": "companion", "op": "set", "report": report.as_slice() })).map(drop)
    }
}
