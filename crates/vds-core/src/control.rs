// SPDX-License-Identifier: MIT
//! Requests on vdsd's control socket.

use crate::companion::Runtime;
use crate::config::{ConfigDb, ControllerConfig, ControllerTarget, Profile, format_ports, normalize_address};
use crate::jsonl::{self, Field, Object, Value};
use crate::log::{Level, Logger, Scope};
use crate::{Result, err};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;

pub const TRACE_INPUT_AUDIO: u32 = 1 << 0;
pub const TRACE_INPUT_CONTROL: u32 = 1 << 1;
pub const TRACE_INPUT: u32 = TRACE_INPUT_AUDIO | TRACE_INPUT_CONTROL;
pub const TRACE_OUTPUT: u32 = 1 << 2;

const CONTEXT: &str = "control request";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControllerStatus {
    pub address: String,
    pub connected: bool,
    pub path: String,
    /// Low nibble capacity 0-10, high nibble charging state.
    pub battery_status: Option<u8>,
    pub rssi: Option<i8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PortStatus {
    pub port: u32,
    pub path: String,
    pub occupied: bool,
    pub address: String,
    pub device_address: String,
}

/// What a request can see and change.
pub struct Control<'a> {
    pub db_path: &'a Path,
    pub controllers: &'a [ControllerStatus],
    pub ports: &'a [PortStatus],
    pub list_targets: &'a dyn Fn() -> Result<Vec<ControllerTarget>>,
    pub trace_flags: &'a mut u32,
    pub reload_requested: &'a mut bool,
    pub companion: &'a mut Runtime,
    pub logger: &'a dyn Logger,
    pub now: Instant,
}

fn trace_scopes(flags: u32) -> Vec<&'static str> {
    [
        (TRACE_INPUT_AUDIO, "input-audio"),
        (TRACE_INPUT_CONTROL, "input-control"),
        (TRACE_OUTPUT, "output"),
    ]
    .into_iter()
    .filter(|(flag, _)| flags & flag != 0)
    .map(|(_, name)| name)
    .collect()
}

pub fn parse_trace_scope(text: &str) -> Result<u32> {
    text.split(',').try_fold(0, |flags, item| {
        Ok(flags
            | match item {
                "all" => TRACE_INPUT | TRACE_OUTPUT,
                "input" => TRACE_INPUT,
                "input-audio" => TRACE_INPUT_AUDIO,
                "input-control" => TRACE_INPUT_CONTROL,
                "output" => TRACE_OUTPUT,
                _ => {
                    return err(
                        "trace scope must be all, input, input-audio, input-control, output, \
                         or comma-separated scopes",
                    );
                }
            })
    })
}

pub fn trace_scope_name(flags: u32) -> String {
    match flags & (TRACE_INPUT | TRACE_OUTPUT) {
        0 => "none".into(),
        TRACE_INPUT => "input".into(),
        flags if flags == TRACE_INPUT | TRACE_OUTPUT => "all".into(),
        flags => trace_scopes(flags).join(","),
    }
}

pub fn error_reply(error: &str) -> String {
    Object::default().bool("OK", false).string("error", error).line()
}

pub fn version_reply(version: &str) -> String {
    Object::default().bool("OK", true).string("version", version).line()
}

fn attach_reply(result: std::result::Result<(), &str>, config: &ControllerConfig) -> String {
    Object::default()
        .bool("OK", result.is_ok())
        .string("error", result.err().unwrap_or(""))
        .string("address", &config.address)
        .array("ports", &config.ports)
        .string("profile", config.profile.name())
        .line()
}

fn detach_reply(result: std::result::Result<(), &str>, address: &str) -> String {
    Object::default()
        .bool("OK", result.is_ok())
        .string("error", result.err().unwrap_or(""))
        .string("address", address)
        .line()
}

/// The request's fields and its "command", when it has one.
pub fn parse_command(request: &str) -> Option<(String, Vec<Field>)> {
    let fields = jsonl::parse_object(request, CONTEXT).ok()?;
    match jsonl::find(&fields, "command")? {
        Value::String(command) => Some((command.clone(), fields)),
        Value::Array(_) => None,
    }
}

impl Control<'_> {
    pub fn handle(&mut self, request: &str) -> String {
        self.dispatch(request).unwrap_or_else(|error| error_reply(&error.0))
    }

    fn dispatch(&mut self, request: &str) -> Result<String> {
        let fields = jsonl::parse_object(request, CONTEXT)?;
        match jsonl::require_string(&fields, "command", CONTEXT)? {
            "attach" => Ok(self.attach(&fields)),
            "detach" => Ok(self.detach(&fields)),
            "list" => self.list(&fields),
            "list-targets" => self.list_targets(&fields),
            "trace" => Ok(self.trace(&fields)),
            "companion" => self.companion.handle_request(
                &fields, self.db_path, self.controllers, self.now, self.logger,
            ),
            command => {
                let error = format!("unknown command: {command}");
                self.warn(&error);
                err(error)
            }
        }
    }

    fn info(&self, text: &str) {
        self.logger.log(Scope::Control, Level::Info, text);
    }

    fn warn(&self, text: &str) {
        self.logger.log(Scope::Control, Level::Warn, text);
    }

    fn attach(&mut self, fields: &[Field]) -> String {
        // The reply shows the config as far as it was read.
        let mut config = ControllerConfig::default();
        if let Err(error) = self.try_attach(fields, &mut config) {
            return attach_reply(Err(&error.0), &config);
        }
        *self.reload_requested = true;
        self.info(&format!(
            "attached controller config {} profile=\"{}\" ports=[{}]",
            config.address, config.profile.name(), format_ports(&config.ports)
        ));
        attach_reply(Ok(()), &config)
    }

    fn try_attach(&self, fields: &[Field], config: &mut ControllerConfig) -> Result<()> {
        const REGISTERED: &str = "address is already registered";
        let address = normalize_address(jsonl::require_string(fields, "address", CONTEXT)?)?;
        let registered = ConfigDb::load(self.db_path)?.find(&address)?.cloned();
        if let Some(registered) = &registered {
            *config = registered.clone();
        }
        jsonl::reject_unknown(fields, &["command", "address", "profile", "ports"], CONTEXT)?;
        if registered.is_some() {
            self.warn(&format!("attach rejected {REGISTERED}: {address}"));
            return err(REGISTERED);
        }

        config.address = address;
        config.profile = Profile::parse(jsonl::require_string(fields, "profile", CONTEXT)?)?;
        config.ports = jsonl::require_array(fields, "ports", CONTEXT)?.to_vec();
        if !(self.list_targets)()?.iter().any(|target| target.address == config.address) {
            let error = "address is not paired, not supported, or not attachable; run \
                         vdsctl list-targets";
            self.warn(&format!("attach rejected {error}"));
            *config = ControllerConfig::default();
            return err(error);
        }

        let devices: Vec<String> = self.ports.iter().map(|port| port.path.clone()).collect();
        let mut raced = None;
        ConfigDb::update(self.db_path, |db| {
            raced = db.find(&config.address)?.cloned();
            if raced.is_some() {
                return Ok(());
            }
            db.upsert(config.clone())?;
            db.validate_assignments(&devices)
        })?;
        if let Some(registered) = raced {
            self.warn(&format!("attach rejected {REGISTERED}: {}", registered.address));
            *config = registered;
            return err(REGISTERED);
        }
        Ok(())
    }

    fn detach(&mut self, fields: &[Field]) -> String {
        const UNREGISTERED: &str = "address is not registered";
        let mut address = String::new();
        let result = (|| {
            let requested = normalize_address(jsonl::require_string(fields, "address", CONTEXT)?)?;
            address = requested.clone();
            if ConfigDb::load(self.db_path)?.find(&requested)?.is_none() {
                address.clear();
            }
            jsonl::reject_unknown(fields, &["command", "address"], CONTEXT)?;
            if address.is_empty() {
                return err(UNREGISTERED);
            }
            let mut removed = false;
            ConfigDb::update(self.db_path, |db| {
                removed = db.remove(&requested)?;
                Ok(())
            })?;
            if !removed {
                address.clear();
                return err(UNREGISTERED);
            }
            Ok(())
        })();
        match result {
            Err(error) => detach_reply(Err(&error.0), &address),
            Ok(()) => {
                *self.reload_requested = true;
                self.info(&format!("detached {address}"));
                detach_reply(Ok(()), &address)
            }
        }
    }

    fn list(&self, fields: &[Field]) -> Result<String> {
        jsonl::reject_unknown(fields, &["command"], CONTEXT)?;
        let db = ConfigDb::load(self.db_path)?;
        Ok(db
            .controllers
            .iter()
            .map(|config| {
                let path = self
                    .controllers
                    .iter()
                    .find(|status| status.address == config.address)
                    .filter(|status| status.connected)
                    .map(|status| status.path.as_str());
                Object::default()
                    .string("address", &config.address)
                    .bool("connected", path.is_some())
                    .string("path", path.unwrap_or(""))
                    .string("profile", config.profile.name())
                    .array("ports", &config.ports)
                    .line()
            })
            .collect())
    }

    fn list_targets(&self, fields: &[Field]) -> Result<String> {
        jsonl::reject_unknown(fields, &["command"], CONTEXT)?;
        let db = ConfigDb::load(self.db_path)?;
        let mut targets = (self.list_targets)()?;
        targets.sort_by(|a, b| a.address.cmp(&b.address));
        targets
            .iter()
            .map(|target| {
                Ok(Object::default()
                    .string("address", &target.address)
                    .string("name", &target.name)
                    .bool("online", target.online)
                    .bool("registered", db.find(&target.address)?.is_some())
                    .line())
            })
            .collect()
    }

    fn trace(&mut self, fields: &[Field]) -> String {
        let result = (|| {
            jsonl::reject_unknown(fields, &["command", "mode", "scope"], CONTEXT)?;
            let mode = jsonl::require_string(fields, "mode", CONTEXT)?;
            let scope = parse_trace_scope(jsonl::require_string(fields, "scope", CONTEXT)?)?;
            match mode {
                "on" => *self.trace_flags |= scope,
                "off" => *self.trace_flags &= !scope,
                _ => return err("trace mode must be on or off"),
            }
            Ok((mode, scope))
        })();
        let flags = *self.trace_flags;
        if let Ok((mode, scope)) = &result {
            let state = if *mode == "on" { "enabled" } else { "disabled" };
            self.info(&format!(
                "trace {} {state} active={}", trace_scope_name(*scope), trace_scope_name(flags)
            ));
        }
        Object::default()
            .bool("OK", result.is_ok())
            .string("error", result.err().map_or(String::new(), |error| error.0).as_str())
            .bool("trace", flags & (TRACE_INPUT | TRACE_OUTPUT) != 0)
            .array("scope", trace_scopes(flags).into_iter().map(jsonl::quote))
            .line()
    }
}

/// The last lines of the log, reading at most its final 256 KiB.
fn log_tail(path: &Path, max_lines: usize) -> Vec<String> {
    const TAIL: u64 = 256 * 1024;
    let read = || -> std::io::Result<(bool, Vec<u8>)> {
        let mut file = File::open(path)?;
        let start = file.seek(SeekFrom::End(0))?.saturating_sub(TAIL);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok((start > 0, bytes))
    };
    let Ok((partial, bytes)) = read() else { return Vec::new() };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let lines = &lines[usize::from(partial).min(lines.len())..];
    lines[lines.len().saturating_sub(max_lines)..].iter().map(ToString::to_string).collect()
}

/// `log` request: the log is root-only, so the app reads its tail through the
/// socket and can toggle tracing in the same request.
pub fn handle_log_request(
    fields: &[Field], log_path: &Path, trace_flags: &mut u32, logger: &dyn Logger,
) -> String {
    const CONTEXT: &str = "log request";
    let mut run = || {
        jsonl::reject_unknown(fields, &["command", "lines", "trace", "scope"], CONTEXT)?;
        let mut max_lines = 200;
        if jsonl::find(fields, "lines").is_some() {
            let text = jsonl::require_string(fields, "lines", CONTEXT)?;
            let digits = (1..=5).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
            match text.parse::<usize>() {
                Ok(lines) if digits => max_lines = lines.clamp(1, 1000),
                _ => return err("log lines must be a number"),
            }
        }
        if jsonl::find(fields, "trace").is_some() {
            let mode = jsonl::require_string(fields, "trace", CONTEXT)?;
            let scope = match jsonl::find(fields, "scope") {
                Some(_) => parse_trace_scope(jsonl::require_string(fields, "scope", CONTEXT)?)?,
                None => TRACE_OUTPUT,
            };
            match mode {
                "on" => *trace_flags |= scope,
                "off" => *trace_flags &= !scope,
                _ => return err("log trace must be on or off"),
            }
            logger.log(Scope::Control, Level::Info, &format!(
                "trace {} {mode} (companion diagnostics)", trace_scope_name(scope)
            ));
        }
        Ok(Object::default()
            .bool("OK", true)
            .string("error", "")
            .bool("trace_input", *trace_flags & TRACE_INPUT != 0)
            .bool("trace_output", *trace_flags & TRACE_OUTPUT != 0)
            .array("lines", log_tail(log_path, max_lines).iter().map(|line| jsonl::quote(line)))
            .line())
    };
    run().unwrap_or_else(|error| error_reply(&error.0))
}
