// SPDX-License-Identifier: MIT
//! Daemon log: `timestamp|scope|LEVEL|text` lines.

use crate::{Error, Result};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Bluetooth,
    Companion,
    Config,
    Control,
    Daemon,
    Hid,
    Host,
    InputAudio,
    InputControl,
    Output,
    Port,
    Power,
    Usb,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Self::Bluetooth => "bluetooth",
            Self::Companion => "companion",
            Self::Config => "config",
            Self::Control => "control",
            Self::Daemon => "daemon",
            Self::Hid => "hid",
            Self::Host => "host",
            Self::InputAudio => "input-audio",
            Self::InputControl => "input-control",
            Self::Output => "output",
            Self::Port => "port",
            Self::Power => "power",
            Self::Usb => "usb",
        }
    }
}

pub trait Logger: Send + Sync {
    fn log(&self, scope: Scope, level: Level, text: &str);
}

/// Discards everything (tests).
pub struct NoLog;

impl Logger for NoLog {
    fn log(&self, _: Scope, _: Level, _: &str) {}
}

pub struct FileLogger {
    path: PathBuf,
    file: Mutex<File>,
}

impl FileLogger {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self { path: path.into(), file: Mutex::new(open(path)?) })
    }

    /// Starts writing to a new file after log rotation.
    pub fn reopen(&self) -> Result<()> {
        let file = open(&self.path)?;
        *self.file.lock().unwrap_or_else(PoisonError::into_inner) = file;
        Ok(())
    }
}

fn open(path: &Path) -> Result<File> {
    let fail = |error| Error(format!("failed to open log file: {}: {error}", path.display()));
    if let Some(directory) = path.parent().filter(|directory| !directory.as_os_str().is_empty()) {
        fs::create_dir_all(directory).map_err(fail)?;
    }
    let file = OpenOptions::new().append(true).create(true).open(path).map_err(fail)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o660)).map_err(fail)?;
    }
    Ok(file)
}

impl Logger for FileLogger {
    fn log(&self, scope: Scope, level: Level, text: &str) {
        let time = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z");
        let text = text.replace(['\n', '\r', '|'], " ");
        let line = format!("{time}|{}|{}|{text}\n", scope.name(), level.name());
        // A full disk must not stop the controller.
        let _ = self.file.lock().unwrap_or_else(PoisonError::into_inner).write_all(line.as_bytes());
    }
}
