// SPDX-License-Identifier: MIT
//! Who owns Bluetooth controllers. In "vds" mode bluetoothd runs without its
//! input plugin and vdsd listens for controllers itself. In "normal" mode
//! BlueZ handles them, so other Bluetooth keyboards, mice and controllers
//! work. Switching restarts bluetoothd.
//!
//! With auto switching, vdsd goes to normal mode after no registered
//! controller was connected for a while, and back once BlueZ reports one.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vds_core::jsonl::{self, Field, Object};
use vds_core::log::{Level, Logger, Scope};
use vds_core::{Error, Result};

const DEFAULT_IDLE_SECONDS: u64 = 120;
const CONTEXT: &str = "bluetooth request";

fn clamp_idle(seconds: u64) -> u64 {
    seconds.clamp(10, 3600)
}

pub struct BluetoothMode {
    settings_path: PathBuf,
    pub normal: bool,
    /// Mode to switch to at the next turn of the main loop.
    pub requested_normal: Option<bool>,
    pub auto: bool,
    pub idle_seconds: u64,
    pub idle_since: Option<Instant>,
    /// Why the last switch failed.
    pub last_error: String,
}

impl BluetoothMode {
    /// Settings live beside the database.
    pub fn load(db_path: &Path, normal: bool) -> Self {
        let mut mode = Self {
            settings_path: db_path.with_file_name("bluetooth-mode"),
            normal,
            requested_normal: None,
            auto: false,
            idle_seconds: DEFAULT_IDLE_SECONDS,
            idle_since: None,
            last_error: String::new(),
        };
        let text = fs::read_to_string(&mode.settings_path).unwrap_or_default();
        for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
            match key {
                "auto" => mode.auto = value == "1",
                "idle_seconds" => {
                    mode.idle_seconds = value.parse().map_or(mode.idle_seconds, clamp_idle);
                }
                _ => {}
            }
        }
        mode
    }

    fn save(&self, logger: &dyn Logger) {
        let path = &self.settings_path;
        let temporary = path.with_extension("tmp");
        let text = format!("auto={}\nidle_seconds={}\n", u8::from(self.auto), self.idle_seconds);
        let saved = fs::write(&temporary, text).and_then(|()| fs::rename(&temporary, path));
        if let Err(error) = saved {
            logger.log(Scope::Bluetooth, Level::Error,
                &format!("failed to save {}: {error}", path.display()));
        }
    }

    pub fn idle_timeout(&self) -> Duration {
        Duration::from_secs(self.idle_seconds)
    }

    /// Answers a `bluetooth` control request.
    pub fn handle_request(&mut self, fields: &[Field], listening: bool, logger: &dyn Logger) -> String {
        let result = self.change(fields, logger);
        let normal = self.requested_normal.unwrap_or(self.normal);
        Object::default()
            .bool("OK", result.is_ok())
            .string("error", &result.err().map_or(String::new(), |error| error.0))
            .string("mode", if normal { "normal" } else { "vds" })
            .bool("switching", normal != self.normal)
            .bool("listening", listening)
            .bool("auto", self.auto)
            .raw("idle_seconds", self.idle_seconds)
            .string("last_error", &self.last_error)
            .line()
    }

    fn change(&mut self, fields: &[Field], logger: &dyn Logger) -> Result<()> {
        let error = |text: &str| Err(Error(text.into()));
        let optional = |key| match jsonl::find(fields, key) {
            Some(_) => jsonl::require_string(fields, key, CONTEXT).map(Some),
            None => Ok(None),
        };
        jsonl::reject_unknown(fields, &["command", "op", "mode", "auto", "idle_seconds"], CONTEXT)?;
        match jsonl::require_string(fields, "op", CONTEXT)? {
            "get" => return Ok(()),
            "set" => {}
            _ => return error("bluetooth op must be get or set"),
        }
        // Check everything first, so a bad request changes nothing.
        let auto = match optional("auto")? {
            None => None,
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some(_) => return error("bluetooth auto must be on or off"),
        };
        let idle = match optional("idle_seconds")? {
            None => None,
            Some(text) => {
                let valid = text.len() <= 6 && text.bytes().all(|byte| byte.is_ascii_digit());
                match text.parse() {
                    Ok(seconds) if valid => Some(clamp_idle(seconds)),
                    _ => return error("bluetooth idle_seconds must be a number"),
                }
            }
        };
        let normal = match optional("mode")? {
            None => None,
            Some("normal") => Some(true),
            Some("vds") => Some(false),
            Some(_) => return error("bluetooth mode must be normal or vds"),
        };
        self.requested_normal = normal.or(self.requested_normal);
        if auto.is_some() || idle.is_some() {
            self.idle_seconds = idle.unwrap_or(self.idle_seconds);
            if let Some(auto) = auto {
                self.auto = auto;
                self.idle_since = None;
            }
            self.save(logger);
            logger.log(Scope::Bluetooth, Level::Info, &format!(
                "auto switching {} idle_seconds={}", self.auto_name(), self.idle_seconds
            ));
        }
        Ok(())
    }

    pub fn auto_name(&self) -> &'static str {
        if self.auto { "on" } else { "off" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vds_core::control::parse_command;
    use vds_core::log::NoLog;

    #[test]
    fn requests_and_settings() {
        let dir = std::env::temp_dir().join(format!("vdsd-mode-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("vdsd.db");
        let mut mode = BluetoothMode::load(&db, false);
        assert_eq!((mode.auto, mode.idle_seconds), (false, 120));
        let ask = |mode: &mut BluetoothMode, request: &str| {
            let (_, fields) = parse_command(request).unwrap();
            mode.handle_request(&fields, true, &NoLog)
        };
        assert_eq!(
            ask(&mut mode, r#"{"command":"bluetooth","op":"get"}"#),
            "{\"OK\":true,\"error\":\"\",\"mode\":\"vds\",\"switching\":false,\"listening\":true,\
             \"auto\":false,\"idle_seconds\":120,\"last_error\":\"\"}\n"
        );
        let reply = ask(&mut mode,
            r#"{"command":"bluetooth","op":"set","auto":"on","idle_seconds":"5","mode":"normal"}"#);
        assert!(reply.contains(r#""mode":"normal","switching":true"#), "{reply}");
        assert_eq!(mode.requested_normal, Some(true));
        let loaded = BluetoothMode::load(&db, false);
        assert_eq!((loaded.auto, loaded.idle_seconds), (true, 10));

        for (fields, error) in [
            (r#""op":"x""#, "bluetooth op must be get or set"),
            (r#""op":"set","auto":"off","mode":"x""#, "bluetooth mode must be normal or vds"),
            (r#""op":"set","auto":"1""#, "bluetooth auto must be on or off"),
            (r#""op":"set","idle_seconds":"""#, "bluetooth idle_seconds must be a number"),
            (r#""op":"set","idle_seconds":"+5""#, "bluetooth idle_seconds must be a number"),
            (r#""op":"set","idle_seconds":"1234567""#, "bluetooth idle_seconds must be a number"),
        ] {
            let reply = ask(&mut mode, &format!(r#"{{"command":"bluetooth",{fields}}}"#));
            assert!(reply.starts_with(&format!(r#"{{"OK":false,"error":"{error}""#)), "{reply}");
            assert!(mode.auto);
        }
        fs::write(dir.join("bluetooth-mode"), "junk\nauto=0\nidle_seconds=999999\n").unwrap();
        let loaded = BluetoothMode::load(&db, true);
        assert_eq!((loaded.auto, loaded.idle_seconds, loaded.normal), (false, 3600, true));
        fs::remove_dir_all(dir).unwrap();
    }
}
