// SPDX-License-Identifier: AGPL-3.0-only
//! One file with the user's own setup: the settings, trigger profiles and
//! game artwork. A restore is staged, and applied by the next launch before
//! anything has loaded the settings. Also the move from the app's old name.

use crate::Result;
use crate::settings_store::{write_file, write_json};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};
use std::fs;
use std::io;
use std::path::Path;

const FORMAT: &str = "opends5-backup";
const VERSION: f64 = 1.0;
const PENDING: &str = "pending-restore";
const SETTINGS: &str = "settings.json";
const FOLDERS: [&str; 2] = ["trigger-profiles", "game-artwork"];
/// Runtime state in a backed-up folder.
const SKIPPED: &str = "trigger-profiles/engine-state.json";
/// These describe this PC, so a restore keeps the current values.
const MACHINE_SETTINGS: [&str; 4] =
    ["installedModuleSourceHash", "lastUpdateCheckAt", "setupSkipped", "launchAtStartupEnabled"];

const LEGACY_NAME: &str = "DS5 Bridge";
const LEGACY_MARKER: &str = ".migrated-from-ds5-bridge";
const LEGACY_ITEMS: [&str; 4] = [SETTINGS, "window-state.json", "trigger-profiles", "profile-library"];

/// A checked backup.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    pub settings: Map<String, Value>,
    /// By "folder/name".
    pub files: Vec<(String, Vec<u8>)>,
}

fn safe_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._ -".contains(c))
}

fn names(folder: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder)? {
        names.extend(entry?.file_name().into_string().ok());
    }
    names.sort();
    Ok(names)
}

/// The text of a new backup file.
pub fn create(user_data: &Path, app_version: &str, now: u64) -> Result<String> {
    // A new install has no settings yet.
    let settings: Value = match fs::read(user_data.join(SETTINGS)) {
        Ok(text) => serde_json::from_slice(&text)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error.into()),
    };
    let mut files = Map::new();
    for folder in FOLDERS {
        for name in names(&user_data.join(folder)).unwrap_or_default() {
            let key = format!("{folder}/{name}");
            let path = user_data.join(&key);
            if key != SKIPPED && safe_name(&name) && fs::metadata(&path)?.is_file() {
                files.insert(key, BASE64.encode(fs::read(path)?).into());
            }
        }
    }
    let backup = json!({
        "format": FORMAT, "version": VERSION as u32, "appVersion": app_version,
        "createdAt": crate::time::iso(now), "settings": settings, "files": files,
    });
    Ok(serde_json::to_string_pretty(&backup)? + "\n")
}

/// The errors are for the user.
pub fn parse(text: &str) -> Result<Backup> {
    const NOT_A_BACKUP: &str = "This file isn't an OpenDS5 settings backup.";
    let mut value: Value = serde_json::from_str(text).map_err(|_| NOT_A_BACKUP)?;
    if value.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(NOT_A_BACKUP.into());
    }
    if !value.get("version").and_then(Value::as_f64).is_some_and(|version| version <= VERSION) {
        return Err("This backup was made by a newer OpenDS5. Update OpenDS5, then restore it.".into());
    }
    let Some(Value::Object(settings)) = value.get_mut("settings").map(Value::take) else {
        return Err("This backup has no settings in it.".into());
    };
    let contents = match value.get_mut("files").map(Value::take) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(files)) => files,
        Some(_) => return Err(NOT_A_BACKUP.into()),
    };
    let mut files = Vec::new();
    for (key, contents) in contents {
        let expected = key.split_once('/')
            .is_some_and(|(folder, name)| FOLDERS.contains(&folder) && safe_name(name));
        let Some(contents) = contents.as_str().filter(|_| expected) else {
            return Err(format!("This backup has an unexpected file in it ({key}).").into());
        };
        let contents = BASE64.decode(contents)
            .map_err(|_| format!("This backup has a damaged file in it ({key})."))?;
        files.push((key, contents));
    }
    Ok(Backup { settings, files })
}

fn remove(path: &Path) -> io::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn copy_all(from: &Path, to: &Path) -> io::Result<()> {
    if !fs::metadata(from)?.is_dir() {
        return fs::copy(from, to).map(drop);
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy_all(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

/// Prepares the backup for the next launch.
pub fn stage(user_data: &Path, backup: &Backup) -> io::Result<()> {
    let pending = user_data.join(PENDING);
    remove(&pending)?;
    for folder in FOLDERS {
        fs::create_dir_all(pending.join(folder))?;
    }
    for (key, contents) in &backup.files {
        write_file(&pending.join(key), contents)?;
    }
    // Last: its presence marks the staged restore as complete.
    write_json(&pending.join(SETTINGS), &backup.settings)
}

/// Applies a complete staged restore. Returns whether there was one.
pub fn apply_staged(user_data: &Path) -> Result<bool> {
    let pending = user_data.join(PENDING);
    let staged = pending.join(SETTINGS);
    if !staged.exists() {
        remove(&pending)?;
        return Ok(false);
    }
    let mut settings: Map<String, Value> = serde_json::from_slice(&fs::read(staged)?)?;
    let current = user_data.join(SETTINGS);
    let text = fs::read(&current).unwrap_or_default();
    let mut machine: Map<String, Value> = serde_json::from_slice(&text).unwrap_or_default();
    for key in MACHINE_SETTINGS {
        match machine.remove(key) {
            Some(value) => settings.insert(key.into(), value),
            None => settings.shift_remove(key),
        };
    }
    for folder in FOLDERS {
        let target = user_data.join(folder);
        fs::create_dir_all(&target)?;
        for entry in fs::read_dir(&target)? {
            let entry = entry?;
            if user_data.join(SKIPPED) != entry.path() {
                remove(&entry.path())?;
            }
        }
        copy_all(&pending.join(folder), &target)?;
    }
    write_json(&current, &settings)?;
    remove(&pending)?;
    Ok(true)
}

/// Copies what the app saved under its old name, once. An item that fails is
/// tried again on the next launch.
pub fn migrate_legacy(user_data: &Path, now: u64) -> io::Result<()> {
    let old = user_data.with_file_name(LEGACY_NAME);
    let marker = user_data.join(LEGACY_MARKER);
    if old == user_data || !old.exists() || marker.exists() {
        return Ok(());
    }
    fs::create_dir_all(user_data)?;
    for item in LEGACY_ITEMS {
        let (from, to) = (old.join(item), user_data.join(item));
        if from.exists() && !to.exists() {
            copy_all(&from, &to)?;
        }
    }
    let note = format!("migrated from \"{}\" at {}\n", old.display(), crate::time::iso(now));
    fs::write(marker, note)
}
