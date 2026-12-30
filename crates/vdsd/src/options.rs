// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! vdsd's command line.

use std::path::PathBuf;
use vds_core::config::MAX_PORTS;
use vds_core::{Error, Result};
use vds_protocol::audio::DEFAULT_SPEAKER_BOOST_DB;

/// The control socket, a named pipe on Windows.
pub const SOCKET: &str = if cfg!(windows) { r"\\.\pipe\vdsd" } else { "/run/vdsd.sock" };
const SOCKET_OPTION: &str = if cfg!(windows) { "--pipe" } else { "--socket" };
const OVERRIDE_SCRIPT: &str = "/usr/share/opends5/override-bluetoothd.sh";

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    pub db_path: PathBuf,
    pub log_path: PathBuf,
    pub socket: PathBuf,
    /// Virtual ports to offer.
    pub max_ports: u32,
    /// Switches BlueZ's input plugin on and off.
    pub bluetooth_override_script: PathBuf,
    pub speaker_boost_db: f32,
    /// Lets the host use the controller's mic whatever the app says.
    pub mic: bool,
    pub help: bool,
}

#[cfg(not(windows))]
fn default_paths() -> [PathBuf; 2] {
    ["/var/lib/vds/vdsd.db".into(), "/var/log/vdsd.log".into()]
}

#[cfg(windows)]
fn default_paths() -> [PathBuf; 2] {
    let data = std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into());
    ["vdsd.db", "vdsd.log"].map(|name| PathBuf::from(&data).join("vDS").join(name))
}

impl Default for Options {
    fn default() -> Self {
        let [db_path, log_path] = default_paths();
        Self {
            db_path,
            log_path,
            socket: SOCKET.into(),
            max_ports: MAX_PORTS,
            bluetooth_override_script: OVERRIDE_SCRIPT.into(),
            speaker_boost_db: DEFAULT_SPEAKER_BOOST_DB,
            mic: false,
            help: false,
        }
    }
}

pub fn usage(version: &str) -> String {
    let [db_path, log_path] = default_paths();
    let (db_path, log_path) = (db_path.display(), log_path.display());
    let script = if cfg!(windows) {
        String::new()
    } else {
        format!("[--bluetooth-override-script {OVERRIDE_SCRIPT}] ")
    };
    format!(
        "vdsd ({version}): vDS daemon - Copyright (C) 2026 Jihong Min
usage:
  vdsd [--db-path {db_path}] [--log {log_path}] [--max-ports 1-4] [{SOCKET_OPTION} {SOCKET}] \
{script}[--speaker-boost-db 0-18] [--mic|--no-mic]
"
    )
}

impl Options {
    /// Parses `args` (without the program name), up to a --help.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let error = |text: String| Err(Error(text));
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let mut value = |what: &str| {
                args.next().ok_or_else(|| Error(format!("{arg} requires a {what}")))
            };
            match arg.as_str() {
                "--db-path" => options.db_path = value("path")?.into(),
                "--log" => options.log_path = value("path")?.into(),
                SOCKET_OPTION => options.socket = value("value")?.into(),
                "--bluetooth-override-script" => {
                    options.bluetooth_override_script = value("value")?.into();
                }
                "--max-ports" => match value("value")?.parse() {
                    Ok(ports @ 1..=MAX_PORTS) => options.max_ports = ports,
                    _ => return error("--max-ports must be 1-4".into()),
                },
                "--speaker-boost-db" => match value("value")?.parse() {
                    Ok(boost) if (0.0..=18.0).contains(&boost) => options.speaker_boost_db = boost,
                    Ok(_) => return error("--speaker-boost-db must be 0-18".into()),
                    Err(_) => return error("--speaker-boost-db needs a number".into()),
                },
                "--mic" => options.mic = true,
                "--no-mic" => options.mic = false,
                "--help" | "-h" => {
                    options.help = true;
                    break;
                }
                _ => return error(format!("unknown argument: {arg}")),
            }
        }
        Ok(options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Options> {
        Options::parse(line.split_whitespace().map(String::from))
    }

    #[test]
    fn options() {
        assert_eq!(parse(""), Ok(Options::default()));
        let options = parse(
            &format!("--db-path a --log b {SOCKET_OPTION} c --max-ports 2 --bluetooth-override-script d \
             --speaker-boost-db 7.5 --mic"),
        );
        assert_eq!(options, Ok(Options {
            db_path: "a".into(),
            log_path: "b".into(),
            socket: "c".into(),
            max_ports: 2,
            bluetooth_override_script: "d".into(),
            speaker_boost_db: 7.5,
            mic: true,
            help: false,
        }));
        assert!(!parse("--mic --no-mic").unwrap().mic);
        assert!(parse("-h --nonsense").unwrap().help);
        for (line, text) in [
            ("--log", "--log requires a path"),
            ("--max-ports", "--max-ports requires a value"),
            ("--max-ports 0", "--max-ports must be 1-4"),
            ("--max-ports 5", "--max-ports must be 1-4"),
            ("--speaker-boost-db NaN", "--speaker-boost-db must be 0-18"),
            ("--speaker-boost-db 18.1", "--speaker-boost-db must be 0-18"),
            ("--speaker-boost-db loud", "--speaker-boost-db needs a number"),
            ("--nope", "unknown argument: --nope"),
        ] {
            assert_eq!(parse(line).unwrap_err().0, text);
        }
    }
}
