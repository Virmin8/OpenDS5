// SPDX-License-Identifier: AGPL-3.0-only
//! The real programs on Windows (or Wine). Batch files stand in for
//! usbip.exe and HidHide, and no controller is there.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use vdsd::windows::pipe;

const VDSD: &str = env!("CARGO_BIN_EXE_vdsd");
const WAIT: Duration = Duration::from_secs(20);

struct Daemon {
    dir: PathBuf,
    pipe: String,
    child: Child,
}

fn tool(dir: &Path, name: &str, script: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("@echo off\r\n{script}\r\n")).unwrap();
    path
}

fn command(dir: &Path, pipe: &str) -> Command {
    let mut command = Command::new(VDSD);
    command
        .args(["--db-path".as_ref(), dir.join("vdsd.db").as_os_str()])
        .args(["--log".as_ref(), dir.join("vdsd.log").as_os_str()])
        .args(["--pipe", pipe])
        .stderr(Stdio::piped());
    command
}

fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vdsd-exe-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

impl Daemon {
    fn start(name: &str) -> Self {
        let dir = test_dir(name);
        let pipe = format!(r"\\.\pipe\vdsd-test-{}-{name}", std::process::id());
        let usbip = tool(&dir, "usbip.cmd", "echo Imported USB devices");
        let vdsd = std::path::absolute(VDSD).unwrap();
        let hidhide = tool(&dir, "hidhide.cmd", &format!("echo --app-reg \"{}\"", vdsd.display()));
        let child = command(&dir, &pipe)
            .env("VDS_USBIP_EXE", usbip)
            .env("VDS_HIDHIDE_CLI", hidhide)
            .spawn()
            .unwrap();
        let mut daemon = Self { dir, pipe, child };
        let deadline = Instant::now() + WAIT;
        while pipe::request(&daemon.pipe, r#"{"command":"version"}"#).is_err() {
            let status = daemon.child.try_wait().unwrap();
            assert!(status.is_none() && Instant::now() < deadline, "{status:?} {}", daemon.log());
            std::thread::sleep(Duration::from_millis(50));
        }
        daemon
    }

    fn ask(&self, request: &str) -> String {
        pipe::request(&self.pipe, request).unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("vdsd.log")).unwrap_or_default()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn serves_the_pipe() {
    let daemon = Daemon::start("pipe");
    let version = format!("{{\"OK\":true,\"version\":\"{}\"}}\n", vdsd::VERSION);
    assert_eq!(daemon.ask("{\"command\":\"version\"}\n"), version);
    assert_eq!(daemon.ask(r#"{"command":"list"}"#), "");
    // Wine cannot search for paired devices.
    let failed = "listing Bluetooth devices failed";
    let targets = daemon.ask(r#"{"command":"list-targets"}"#);
    assert!(targets.is_empty() || targets.contains(failed), "{targets}");
    let reply = daemon.ask(
        r#"{"command":"attach","address":"aa:bb:cc:dd:ee:ff","profile":"","ports":[]}"#,
    );
    assert!(reply.contains("not attachable") || reply.contains(failed), "{reply}");
    assert!(daemon.ask(r#"{"command":"log"}"#).contains("Windows daemon started"));

    // Silent clients hold up nobody.
    let open = || std::fs::OpenOptions::new().read(true).write(true).open(&daemon.pipe);
    let mut silent = Vec::new();
    while silent.len() < 5 {
        match open() {
            Ok(client) => silent.push(client),
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    let start = Instant::now();
    assert_eq!(daemon.ask(r#"{"command":"version"}"#), version);
    assert!(start.elapsed() < Duration::from_millis(900), "{:?}", start.elapsed());

    // Many at once.
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..20 {
                    assert_eq!(daemon.ask(r#"{"command":"version"}"#), version);
                }
            });
        }
    });
    let log = daemon.log();
    assert!(!log.contains("|WARN|") && !log.contains("|ERROR|"), "{log}");
}

#[test]
fn needs_its_tools() {
    let dir = test_dir("tools");
    let output = command(&dir, r"\\.\pipe\vdsd-test-none")
        .env("VDS_USBIP_EXE", dir.join("missing.exe"))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("usbip-win2 is not installed"), "{error}");
    std::fs::remove_dir_all(dir).unwrap();
}
