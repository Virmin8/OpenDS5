// SPDX-License-Identifier: AGPL-3.0-only
//! Short-lived helper programs.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;
use std::thread;
use std::time::{Duration, Instant};

/// Set by an AppImage or its launcher, whatever their value.
const LAUNCHER_ONLY: [&str; 6] =
    ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "GTK_THEME", "PYTHONDONTWRITEBYTECODE"];

/// The folder of the AppImage this runs from. Its variables alone could be
/// another app's.
pub fn app_dir() -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("APPDIR")?);
    std::env::current_exe().ok()?.starts_with(folder.canonicalize().ok()?).then_some(folder)
}

/// How to undo what the launcher did to these variables: the new value, or
/// `None` to remove it.
fn undo(
    variables: impl Iterator<Item = (String, String)>, folder: &str,
) -> Vec<(String, Option<String>)> {
    let undo = |(name, value): (String, String)| {
        if LAUNCHER_ONLY.contains(&name.as_str()) {
            return Some((name, None));
        }
        if !value.contains(folder) {
            return None;
        }
        let own = |part: &&str| !part.is_empty() && !part.starts_with(folder);
        let kept = value.split(':').filter(own).collect::<Vec<_>>().join(":");
        Some((name, Some(kept).filter(|kept| !kept.is_empty())))
    };
    variables.filter_map(undo).collect()
}

static UNDO: LazyLock<Vec<(String, Option<String>)>> = LazyLock::new(|| {
    let Some(folder) = app_dir() else { return Vec::new() };
    let text = |value: OsString| value.into_string().ok();
    let variables = std::env::vars_os().filter_map(|(name, value)| Some((text(name)?, text(value)?)));
    undo(variables, &folder.to_string_lossy())
});

/// An AppImage's launcher points `LD_LIBRARY_PATH` and more at its own files,
/// which could break the system's programs. Takes that away from a command.
pub fn clean(command: &mut Command) -> &mut Command {
    for (name, value) in UNDO.iter() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    command
}

/// A program of the system, started as if from the desktop.
pub fn program(name: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(name);
    clean(&mut command);
    command
}

fn read(stream: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut output = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut output);
        }
        output
    })
}

/// Runs a program to its end, but not longer than this.
pub fn output(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (stdout, stderr) = (read(child.stdout.take()), read(child.stderr.take()));
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(5));
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// The output of a program that has to succeed.
pub fn text(command: &mut Command, limit: Duration) -> crate::Result<String> {
    let output = output(command, limit)?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(if error.is_empty() { format!("the helper failed: {}", output.status) } else { error }.into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn undoes_what_an_appimage_launcher_sets() {
        let variables = [
            ("GTK_THEME", "Adwaita:dark"),
            ("PYTHONHOME", "/tmp/.mount_x/usr/"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib/:/tmp/.mount_x/lib/:"),
            ("PATH", "/tmp/.mount_x/usr/bin/:/usr/local/bin:/usr/bin"),
            ("HOME", "/home/u"),
        ];
        let owned = variables.iter().map(|(name, value)| (name.to_string(), value.to_string()));
        let expected = [
            ("GTK_THEME", None),
            ("PYTHONHOME", None),
            ("LD_LIBRARY_PATH", None),
            ("PATH", Some("/usr/local/bin:/usr/bin")),
        ];
        assert_eq!(super::undo(owned, "/tmp/.mount_x"),
                   expected.map(|(name, value)| (name.to_string(), value.map(str::to_string))));
    }
}
