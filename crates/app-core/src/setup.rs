// SPDX-License-Identifier: AGPL-3.0-only
//! The installer that comes with the app: it sets up vdsd and the driver,
//! after asking for a password itself.

use crate::{Result, command};
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const PLAN_TIMEOUT: Duration = Duration::from_secs(60);
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const INSTALLED_VDSD: &str = "/usr/local/bin/vdsd";

pub struct Installer {
    pub script: PathBuf,
    pub version: String,
}

/// A line of `--json-progress`, which the interface gets as it is.
pub fn progress(line: &str) -> Option<Value> {
    let event: Value = serde_json::from_str(line.trim()).ok()?;
    let valid = match event["event"].as_str()? {
        "plan" => event["steps"].is_array(),
        "step" => event["index"].is_number(),
        "done" => event["exit"].is_number(),
        _ => false,
    };
    valid.then_some(event)
}

/// The steps in the output of `--dry-run`: "  1. Install vdsd".
pub fn plan_steps(output: &str) -> Vec<String> {
    output.lines().filter_map(|line| {
        let (number, step) = line.strip_prefix("  ")?.split_once(". ")?;
        (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then(|| step.to_owned())
    }).collect()
}

/// The Windows installer's name for an option.
#[cfg(windows)]
fn windows_option(option: &str) -> &str {
    match option {
        "--dry-run" => "-DryRun",
        "--yes" => "-Yes",
        "--json-progress" => "-JsonProgress",
        "--uninstall" => "-Uninstall",
        "--purge" => "-Purge",
        "--rebuild-module" => "-RebuildModule",
        option => option,
    }
}

impl Installer {
    fn command(&self, options: &[&str]) -> Command {
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut command = Command::new("powershell.exe");
            command.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&self.script)
                .args(options.iter().map(|option| windows_option(option)))
                .creation_flags(CREATE_NO_WINDOW);
            command
        };
        #[cfg(unix)]
        let mut command = {
            let mut command = command::program("bash");
            command.arg(&self.script).args(options);
            // The script copies its files from the AppImage, and the AppImage itself.
            if command::app_dir().is_some() {
                for name in ["APPDIR", "APPIMAGE"] {
                    if let Some(value) = std::env::var_os(name) {
                        command.env(name, value);
                    }
                }
            }
            command
        };
        command.env("OPENDS5_MODULE_VERSION", &self.version);
        command
    }

    /// What it would do here.
    pub fn plan(&self) -> Result<Vec<String>> {
        Ok(plan_steps(&command::text(&mut self.command(&["--dry-run", "--yes"]), PLAN_TIMEOUT)?))
    }

    /// Returns the exit code. `update` tells that the app was updated.
    pub fn install(&self, update: bool, event: &mut dyn FnMut(Value)) -> i32 {
        self.run(&["--yes", "--json-progress"], update.then_some("--rebuild-module"), event)
    }

    /// `purge` also removes the app's settings.
    pub fn uninstall(&self, purge: bool, event: &mut dyn FnMut(Value)) -> i32 {
        self.run(&["--uninstall", "--yes", "--json-progress"], purge.then_some("--purge"), event)
    }

    fn run(&self, options: &[&str], more: Option<&str>, event: &mut dyn FnMut(Value)) -> i32 {
        let options: Vec<_> = options.iter().copied().chain(more).collect();
        let child = self.command(&options).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                log::warn!("The installer did not start: {error}");
                return 1;
            }
        };
        if let Some(output) = child.stdout.take() {
            let lines = BufReader::new(output).split(b'\n').map_while(|line| line.ok());
            lines.filter_map(|line| progress(&String::from_utf8_lossy(&line))).for_each(event);
        }
        child.wait().ok().and_then(|status| status.code()).unwrap_or(1)
    }

    /// From a terminal: `--install-system` and `--uninstall-system`.
    pub fn run_in_terminal(&self, options: &[&str]) -> i32 {
        self.command(options).status().ok().and_then(|status| status.code()).unwrap_or(1)
    }
}

/// Until vdsd runs with the kernel's virtual USB host, and as long as the
/// module of older versions is still there.
pub fn is_needed(modules: &Path, service_active: impl FnOnce() -> bool) -> bool {
    !modules.join("vhci_hcd").exists() || modules.join("vds_hcd").exists() || !service_active()
}

pub fn service_active() -> bool {
    let mut query = command::program("systemctl");
    command::output(query.args(["is-active", "--quiet", "vdsd.service"]), QUERY_TIMEOUT)
        .is_ok_and(|output| output.status.success())
}

/// On Windows until vdsd's service is there, in the version of this app.
pub fn is_windows_setup_needed(bundled: &Path, installed: &Path, service_installed: impl FnOnce() -> bool) -> bool {
    // Without a bundled vdsd there is nothing to update to.
    !service_installed() || fs::read(bundled).is_ok_and(|bundled| fs::read(installed).ok() != Some(bundled))
}

/// What driver is installed; `None` when the installer never ran.
pub fn driver_version() -> Option<String> {
    let mut query = command::program("modinfo");
    let old = command::text(query.args(["-F", "version", "vds_hcd"]), QUERY_TIMEOUT).unwrap_or_default();
    match old.trim() {
        "" => Path::new(INSTALLED_VDSD).exists().then(|| "vhci_hcd".into()),
        old => Some(format!("legacy-vds_hcd-{old}")),
    }
}

/// Which sources the bundled vdsd is from.
pub fn driver_hash(folder: &Path) -> Option<String> {
    let hash = fs::read_to_string(folder.join("SOURCE_HASH")).ok()?;
    Some(hash.trim().to_owned()).filter(|hash| !hash.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reinstall {
    No,
    /// It is current, but that was never noted.
    Note,
    Yes,
}

/// Whether an updated app has to reinstall the driver. Only when its sources
/// changed: every time it asks for a password.
pub fn decide_reinstall(bundled: &str, recorded: &str, installed_version: Option<&str>, app_version: &str) -> Reinstall {
    match installed_version {
        None => Reinstall::No,
        _ if bundled.is_empty() || recorded == bundled => Reinstall::No,
        Some(installed) if recorded.is_empty() && installed == app_version => Reinstall::Note,
        Some(_) => Reinstall::Yes,
    }
}
