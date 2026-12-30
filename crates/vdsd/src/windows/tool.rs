// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! The command-line tools of HidHide and usbip-win2.

use std::ffi::OsStr;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use vds_core::{Error, Result};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);

pub struct Tool {
    pub name: &'static str,
    /// Overrides where it is.
    variable: &'static str,
    /// Below the program directory.
    location: &'static str,
}

pub const USBIP: Tool =
    Tool { name: "usbip.exe", variable: "VDS_USBIP_EXE", location: r"USBip\usbip.exe" };
pub const HIDHIDE: Tool = Tool {
    name: "HidHideCLI",
    variable: "VDS_HIDHIDE_CLI",
    location: r"Nefarius Software Solutions\HidHide\x64\HidHideCLI.exe",
};

impl Tool {
    fn path(&self) -> Option<PathBuf> {
        let variable = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        let installed = || {
            let programs = variable("ProgramW6432").or_else(|| variable("ProgramFiles"))?;
            Some(PathBuf::from(programs).join(self.location))
        };
        variable(self.variable).map(PathBuf::from).or_else(installed).filter(|path| path.is_file())
    }

    pub fn available(&self) -> bool {
        self.path().is_some()
    }

    fn error(&self, text: impl std::fmt::Display) -> Error {
        Error(format!("{} {text}", self.name))
    }

    /// Starts it without a window. Its input ends at once.
    pub fn start(&self, args: &[impl AsRef<OsStr>], output: bool) -> Result<Child> {
        let path = self.path().ok_or_else(|| self.error("is unavailable"))?;
        let output = || if output { Stdio::piped() } else { Stdio::null() };
        let mut child = Command::new(path)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(output())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| self.error(format!("did not start: {error}")))?;
        drop(child.stdin.take());
        Ok(child)
    }

    /// Runs it and returns what it printed.
    pub fn run(&self, args: &[impl AsRef<OsStr>]) -> Result<String> {
        let mut child = self.start(args, true)?;
        let mut stdout = child.stdout.take().expect("piped above");
        let reader = std::thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stdout.read_to_end(&mut output);
            output
        });
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            match self.poll(&mut child)? {
                Some(status) => break status,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    return Err(self.error("timed out"));
                }
                None => std::thread::sleep(POLL),
            }
        };
        self.check(status)?;
        Ok(String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned())
    }

    pub fn poll(&self, child: &mut Child) -> Result<Option<ExitStatus>> {
        child.try_wait().map_err(|error| self.error(format!("wait failed: {error}")))
    }

    pub fn check(&self, status: ExitStatus) -> Result<()> {
        match status.success() {
            true => Ok(()),
            false => Err(self.error(format!("failed with {status}"))),
        }
    }
}
