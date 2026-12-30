// SPDX-License-Identifier: AGPL-3.0-only
//! The trigger profiles on disk, one file each.

use crate::Result;
use crate::settings_store::write_json;
use crate::trigger_profiles::{DEFAULT_PROFILE_ID, Source, TriggerProfile, unique_id, validate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const STATE_FILE: &str = "engine-state.json";
pub const MAX_FILE_BYTES: usize = 262_144;

/// Whether the engine runs, and with which profile the user pinned.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EngineState {
    pub enabled: bool,
    pub pinned_profile_id: Option<String>,
}

pub struct ProfileStore {
    folder: PathBuf,
}

/// A profile file the user picked.
pub fn read_for_import(path: &Path) -> Result<Value> {
    if fs::metadata(path)?.len() > MAX_FILE_BYTES as u64 {
        return Err(format!("File exceeds {MAX_FILE_BYTES} bytes").into());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

impl ProfileStore {
    pub fn open(folder: PathBuf) -> Result<Self> {
        fs::create_dir_all(&folder)?;
        Ok(Self { folder })
    }

    pub fn load_engine_state(&self) -> EngineState {
        let text = fs::read(self.folder.join(STATE_FILE)).unwrap_or_default();
        let state: Value = serde_json::from_slice(&text).unwrap_or_default();
        EngineState {
            enabled: state["enabled"] == true,
            pinned_profile_id: state["pinnedProfileId"].as_str().map(str::to_owned),
        }
    }

    pub fn save_engine_state(&self, state: &EngineState) -> std::io::Result<()> {
        write_json(&self.folder.join(STATE_FILE), state)
    }

    /// The default profile, then the others by name.
    pub fn list(&self) -> Vec<TriggerProfile> {
        let mut files: Vec<_> = fs::read_dir(&self.folder).into_iter().flatten().flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
            .filter(|path| !path.ends_with(STATE_FILE))
            .collect();
        files.sort();
        let mut profiles = vec![TriggerProfile::default_profile()];
        for path in files {
            let read = || validate(&serde_json::from_slice(&fs::read(&path)?)?).map_err(Into::into);
            let profile: Result<TriggerProfile> = read();
            match profile {
                // A later file with the same id wins.
                Ok(profile) => match profiles.iter_mut().find(|other| other.id == profile.id) {
                    Some(other) => *other = profile,
                    None => profiles.push(profile),
                },
                Err(error) => log::warn!("Skipping trigger profile {}: {error}", path.display()),
            }
        }
        profiles[1..].sort_by(|a, b| crate::js::locale_compare(&a.name, &b.name));
        profiles
    }

    pub fn get(&self, id: &str) -> Option<TriggerProfile> {
        self.list().into_iter().find(|profile| profile.id == id)
    }

    /// Checks and saves a profile the interface or a file provided.
    pub fn save(&self, mut profile: Value, now: u64) -> Result<TriggerProfile> {
        if let Value::Object(profile) = &mut profile {
            profile.insert("updatedAtMs".into(), now.into());
        }
        let profile = validate(&profile).map_err(|error| format!("Invalid trigger profile: {error}"))?;
        write_json(&self.path(&profile.id), &profile)?;
        Ok(profile)
    }

    /// Always adds a copy, with its own id and name. `library_file` is where
    /// in the library it came from.
    pub fn import(&self, profile: &Value, source: Source, library_file: Option<&str>, now: u64) -> Result<TriggerProfile> {
        let mut profile = validate(profile)?;
        let existing = self.list();
        let taken = |name: &str| existing.iter().any(|profile| profile.name == name);
        if taken(&profile.name) {
            let numbered = (2..).map(|n| format!("{} ({n})", profile.name));
            profile.name = numbered.into_iter().find(|name| !taken(name)).expect("a free number");
        }
        profile.id = unique_id(&profile.name, existing.iter().map(|profile| profile.id.as_str()));
        let meta = profile.meta.get_or_insert_default();
        meta.source = Some(source);
        if let Some(file) = library_file {
            meta.library_file = Some(file.into());
        }
        self.save(json!(profile), now)
    }

    /// Replaces an installed profile by the library's version, keeping its
    /// id and name.
    pub fn reset_to_library(&self, id: &str, profile: &Value, now: u64) -> Result<TriggerProfile> {
        let current = self.get(id).ok_or_else(|| format!("No profile with id {id}"))?;
        let mut profile = validate(profile)?;
        profile.id = current.id;
        profile.name = current.name;
        let meta = profile.meta.get_or_insert_default();
        meta.source = Some(Source::Library);
        if let Some(file) = current.meta.and_then(|meta| meta.library_file) {
            meta.library_file = Some(file);
        }
        self.save(json!(profile), now)
    }

    /// Returns whether there was such a profile. The default one stays.
    pub fn delete(&self, id: &str) -> std::io::Result<bool> {
        if id == DEFAULT_PROFILE_ID {
            return Ok(false);
        }
        match fs::remove_file(self.path(id)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            result => result.map(|()| true),
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        // One "_" for each UTF-16 unit, as earlier versions named the files.
        let mut name = String::new();
        for c in id.chars() {
            match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => name.push(c),
                _ => name.extend(std::iter::repeat_n('_', c.len_utf16())),
            }
        }
        self.folder.join(name + ".json")
    }
}
