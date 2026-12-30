// SPDX-License-Identifier: AGPL-3.0-only
//! Keeps the settings in `settings.json`. Every change is saved at once.

use crate::js;
use crate::protocol::RemapButton;
use crate::settings::{
    CUSTOM_PROFILE_ID, ControllerProfile, DEFAULT_PROFILE_ID, Preset, ProfileSettings,
    RemapProfile, Settings, first_user_profile, has_other_user_profile,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const SCHEMA_VERSION: u64 = 3;
const MAX_NAME: usize = 48;

pub struct SettingsStore {
    path: PathBuf,
    settings: Settings,
    /// What the "custom" preset brings back.
    custom: Settings,
}

type Saved<'a> = io::Result<&'a Settings>;

fn to_value(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("settings are plain data")
}

/// The settings with the update's fields replaced.
pub(crate) fn merged(settings: &Settings, update: Value) -> Value {
    let mut merged = to_value(settings);
    if let (Value::Object(merged), Value::Object(update)) = (&mut merged, update) {
        merged.extend(update);
    }
    merged
}

fn with_profile(settings: &ProfileSettings, mut update: Value) -> Value {
    if let (Value::Object(update), Value::Object(profile)) = (&mut update, to_value(settings)) {
        update.extend(profile);
    }
    update
}

fn as_custom(value: Value) -> Settings {
    let mut settings = Settings::normalize(&value);
    settings.selected_preset_id = Preset::Custom;
    settings
}

/// Settings files of earlier versions.
fn migrate(file: &mut Map<String, Value>) {
    let version = file.get("settingsSchemaVersion").and_then(Value::as_f64).unwrap_or(0.0);
    // Version 3: vdsd's speaker boost gives the loudness, so the default gain
    // dropped from 4 to 1.
    let old_default = file.get("speakerGainLevel").and_then(js::integer) == Some(4);
    if version < SCHEMA_VERSION as f64 && old_default {
        file.insert("speakerGainLevel".into(), 1.into());
    }
}

/// A name the user typed, shortened; `None` when it is blank.
fn clean_name(name: &str) -> Option<&str> {
    Some(js::truncate(js::trim(name), MAX_NAME)).filter(|name| !name.is_empty())
}

fn numbered_name<'a>(taken: impl Iterator<Item = &'a str> + Clone) -> String {
    (1..).map(|n| format!("Custom Profile {n}"))
        .find(|name| !taken.clone().any(|other| other == name))
        .expect("numbers do not run out")
}

fn new_id(mut now_ms: u64) -> String {
    let mut digits = Vec::new();
    while now_ms > 0 {
        digits.push(char::from_digit((now_ms % 36) as u32, 36).expect("below 36"));
        now_ms /= 36;
    }
    format!("profile-{}", digits.iter().rev().collect::<String>())
}

/// Replaces the file in one step, so a crash leaves the old or the new one.
pub fn write_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // A settings file that is a link stays one.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let mut name = target.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    let temporary = target.with_file_name(name);
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(contents)?;
    file.sync_all()?;
    std::fs::rename(&temporary, &target)
}

/// As the app has always written its files: indented, ending in a newline.
pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let mut text = serde_json::to_vec_pretty(value)?;
    text.push(b'\n');
    write_file(path, &text)
}

impl SettingsStore {
    /// A missing or unreadable file gives the default settings.
    pub fn open(user_data: &Path) -> Self {
        let path = user_data.join("settings.json");
        let file = std::fs::read_to_string(&path).ok();
        let mut file: Map<_, _> =
            file.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        migrate(&mut file);
        let custom = file.remove("customProfile").filter(|custom| !custom.is_null());
        let settings = Settings::normalize(&Value::Object(file));
        let custom = custom.map(as_custom).unwrap_or_else(|| {
            let is_custom = settings.selected_preset_id == Preset::Custom;
            let from = if is_custom { settings.clone() } else { Settings::default() };
            Settings { selected_preset_id: Preset::Custom, ..from }
        });
        Self { path, settings, custom }
    }

    pub fn get(&self) -> &Settings {
        &self.settings
    }

    fn save(&mut self) -> Saved<'_> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct File<'a> {
            settings_schema_version: u64,
            #[serde(flatten)]
            settings: &'a Settings,
            custom_profile: &'a Settings,
        }
        write_json(&self.path, &File {
            settings_schema_version: SCHEMA_VERSION,
            settings: &self.settings,
            custom_profile: &self.custom,
        })?;
        Ok(&self.settings)
    }

    fn save_and_remember(&mut self) -> Saved<'_> {
        if self.settings.selected_preset_id == Preset::Custom {
            self.custom = self.settings.clone();
        }
        self.save()
    }

    /// Changes the given fields. The selected profile follows the settings
    /// that belong to it.
    pub fn update(&mut self, update: Value) -> Saved<'_> {
        let profile = to_value(&self.settings.profile);
        let changes_profile = update.as_object().is_some_and(|update| {
            update.keys().any(|key| profile.get(key).is_some())
                && !update.contains_key("selectedControllerProfileId")
        });
        self.settings = Settings::normalize(&merged(&self.settings, update));
        if changes_profile {
            self.sync_profile();
        }
        self.save_and_remember()
    }

    /// Stores the current settings in the selected profile. The default
    /// profile never changes: a custom one takes its place.
    fn sync_profile(&mut self) {
        let settings = &mut self.settings;
        if settings.selected_controller_profile_id == DEFAULT_PROFILE_ID {
            settings.selected_controller_profile_id = CUSTOM_PROFILE_ID.into();
            if !settings.controller_profiles.iter().any(|profile| profile.id == CUSTOM_PROFILE_ID) {
                settings.controller_profiles.push(ControllerProfile {
                    id: CUSTOM_PROFILE_ID.into(),
                    name: "Custom".into(),
                    settings: settings.profile.clone(),
                });
            }
        }
        let selected = &settings.selected_controller_profile_id;
        for profile in settings.controller_profiles.iter_mut().filter(|p| p.id == *selected) {
            profile.settings = settings.profile.clone();
        }
        self.settings = Settings::normalize(&to_value(&self.settings));
    }

    /// The same for the button mapping.
    fn sync_remapping(&mut self) {
        let settings = &mut self.settings;
        if settings.selected_button_remapping_profile_id == DEFAULT_PROFILE_ID {
            settings.selected_button_remapping_profile_id = CUSTOM_PROFILE_ID.into();
            if !settings.button_remapping_profiles.iter().any(|profile| profile.id == CUSTOM_PROFILE_ID) {
                settings.button_remapping_profiles.push(RemapProfile {
                    id: CUSTOM_PROFILE_ID.into(),
                    name: "Custom".into(),
                    mappings: settings.button_remapping_draft.clone(),
                });
            }
        }
        let selected = &settings.selected_button_remapping_profile_id;
        for profile in settings.button_remapping_profiles.iter_mut().filter(|p| p.id == *selected) {
            profile.mappings = settings.button_remapping_draft.clone();
        }
        self.settings = Settings::normalize(&to_value(&self.settings));
    }

    pub fn apply_preset(&mut self, preset: Preset, preset_settings: Value) -> Saved<'_> {
        if self.settings.selected_preset_id == Preset::Custom {
            self.custom = self.settings.clone();
        }
        self.settings = if preset == Preset::Custom {
            self.custom.clone()
        } else {
            let mut settings = Settings::normalize(&merged(&self.settings, preset_settings));
            settings.selected_preset_id = preset;
            settings
        };
        self.save()
    }

    /// Everything back to the defaults, except the profiles.
    pub fn restore_defaults(&mut self) -> Saved<'_> {
        self.settings = Settings::normalize(&json!({
            "controllerProfiles": self.settings.controller_profiles,
            "selectedControllerProfileId": DEFAULT_PROFILE_ID,
        }));
        self.custom = as_custom(to_value(&self.settings));
        self.save()
    }

    pub fn select_controller_profile(&mut self, id: &str) -> Saved<'_> {
        let profiles = &self.settings.controller_profiles;
        let profile = profiles.iter().find(|profile| profile.id == id)
            .or_else(|| first_user_profile(profiles))
            .cloned()
            .unwrap_or_default();
        self.update(with_profile(&profile.settings, json!({ "selectedControllerProfileId": profile.id })))
    }

    /// Saves the current settings as a new profile and selects it.
    pub fn save_controller_profile(&mut self, name: Option<&str>, now_ms: u64) -> Saved<'_> {
        let names = self.settings.controller_profiles.iter().map(|profile| profile.name.as_str());
        let name = match name.and_then(clean_name) {
            Some(name) => name.to_owned(),
            None if !names.clone().any(|name| name == "Custom") => "Custom".into(),
            None => numbered_name(names),
        };
        let id = new_id(now_ms);
        let settings = self.settings.profile.clone();
        self.add_controller_profile(ControllerProfile { id: id.clone(), name, settings }, Some(id))
    }

    fn add_controller_profile(&mut self, profile: ControllerProfile, select: Option<String>) -> Saved<'_> {
        let mut profiles = self.settings.controller_profiles.clone();
        profiles.push(profile);
        let mut update = json!({ "controllerProfiles": profiles });
        if let Some(id) = select {
            update["selectedControllerProfileId"] = id.into();
        }
        self.update(update)
    }

    /// Changes one profile; the default one and unknown ones stay as they are.
    fn edit_controller_profile(&mut self, id: &str, edit: impl FnOnce(&mut ControllerProfile)) -> Saved<'_> {
        let mut profiles = self.settings.controller_profiles.clone();
        match profiles.iter_mut().find(|profile| profile.id == id && id != DEFAULT_PROFILE_ID) {
            Some(profile) => edit(profile),
            None => return Ok(&self.settings),
        }
        self.update(json!({ "controllerProfiles": profiles }))
    }

    /// Stores the current settings in the profile.
    pub fn update_controller_profile(&mut self, id: &str) -> Saved<'_> {
        let settings = self.settings.profile.clone();
        self.edit_controller_profile(id, |profile| profile.settings = settings)
    }

    pub fn rename_controller_profile(&mut self, id: &str, name: &str) -> Saved<'_> {
        match clean_name(name) {
            Some(name) => self.edit_controller_profile(id, |profile| profile.name = name.into()),
            None => Ok(&self.settings),
        }
    }

    /// Makes a profile with this id from the current settings, or renames the
    /// one there is. The selection stays.
    pub fn ensure_controller_profile(&mut self, id: &str, name: &str) -> Saved<'_> {
        let name = clean_name(name).unwrap_or("Custom Profile");
        let existing = self.settings.controller_profiles.iter().find(|profile| profile.id == id);
        match existing {
            _ if id == DEFAULT_PROFILE_ID => Ok(&self.settings),
            Some(profile) if profile.name == name => Ok(&self.settings),
            Some(_) => self.rename_controller_profile(id, name),
            None => {
                let settings = self.settings.profile.clone();
                self.add_controller_profile(ControllerProfile { id: id.into(), name: name.into(), settings }, None)
            }
        }
    }

    /// Removes a profile without touching the selection, unless it is selected.
    pub fn remove_controller_profile(&mut self, id: &str) -> Saved<'_> {
        let mut profiles = self.settings.controller_profiles.clone();
        if id == DEFAULT_PROFILE_ID || !profiles.iter().any(|profile| profile.id == id) {
            return Ok(&self.settings);
        }
        if self.settings.selected_controller_profile_id == id {
            return self.delete_controller_profile(id);
        }
        profiles.retain(|profile| profile.id != id);
        self.update(json!({ "controllerProfiles": profiles }))
    }

    /// Removes a profile and selects the first that is left.
    pub fn delete_controller_profile(&mut self, id: &str) -> Saved<'_> {
        let mut profiles = self.settings.controller_profiles.clone();
        let deleting_default = id == DEFAULT_PROFILE_ID;
        if deleting_default && !has_other_user_profile(&profiles) {
            return Ok(&self.settings);
        }
        profiles.retain(|profile| profile.id != id);
        let fallback = profiles.iter().find(|p| p.is_users()).cloned().unwrap_or_default();
        let startup = &self.settings.startup_controller_profile_id;
        self.update(with_profile(&fallback.settings, json!({
            "selectedControllerProfileId": fallback.id,
            "controllerProfiles": profiles,
            "defaultControllerProfileDeleted":
                deleting_default || self.settings.default_controller_profile_deleted,
            "startupControllerProfileId": if startup == id { &fallback.id } else { startup },
        })))
    }

    pub fn set_button_remap(&mut self, button: RemapButton, target: RemapButton) -> Saved<'_> {
        if self.settings.button_remapping_draft.insert(button, target) == Some(target) {
            return Ok(&self.settings);
        }
        self.sync_remapping();
        self.save_and_remember()
    }

    pub fn select_remapping_profile(&mut self, id: &str) -> Saved<'_> {
        let profiles = &self.settings.button_remapping_profiles;
        let profile = profiles.iter().find(|profile| profile.id == id)
            .or(profiles.first())
            .cloned()
            .unwrap_or_default();
        self.update(json!({
            "selectedButtonRemappingProfileId": profile.id,
            "buttonRemappingDraft": profile.mappings,
        }))
    }

    /// Saves the current mapping as a new profile and selects it.
    pub fn save_remapping_profile(&mut self, name: Option<&str>, now_ms: u64) -> Saved<'_> {
        let names = self.settings.button_remapping_profiles.iter().map(|profile| profile.name.as_str());
        let name = name.and_then(clean_name).map_or_else(|| numbered_name(names), str::to_owned);
        let id = new_id(now_ms);
        let mappings = self.settings.button_remapping_draft.clone();
        self.add_remapping_profile(RemapProfile { id: id.clone(), name, mappings }, Some(id))
    }

    fn add_remapping_profile(&mut self, profile: RemapProfile, select: Option<String>) -> Saved<'_> {
        let mut profiles = self.settings.button_remapping_profiles.clone();
        profiles.push(profile);
        let mut update = json!({ "buttonRemappingProfiles": profiles });
        if let Some(id) = select {
            update["selectedButtonRemappingProfileId"] = id.into();
        }
        self.update(update)
    }

    fn edit_remapping_profile(&mut self, id: &str, edit: impl FnOnce(&mut RemapProfile)) -> Saved<'_> {
        let mut profiles = self.settings.button_remapping_profiles.clone();
        match profiles.iter_mut().find(|profile| profile.id == id && id != DEFAULT_PROFILE_ID) {
            Some(profile) => edit(profile),
            None => return Ok(&self.settings),
        }
        self.update(json!({ "buttonRemappingProfiles": profiles }))
    }

    pub fn update_remapping_profile(&mut self, id: &str) -> Saved<'_> {
        let mappings = self.settings.button_remapping_draft.clone();
        self.edit_remapping_profile(id, |profile| profile.mappings = mappings)
    }

    pub fn rename_remapping_profile(&mut self, id: &str, name: &str) -> Saved<'_> {
        match clean_name(name) {
            Some(name) => self.edit_remapping_profile(id, |profile| profile.name = name.into()),
            None => Ok(&self.settings),
        }
    }

    pub fn ensure_remapping_profile(&mut self, id: &str, name: &str) -> Saved<'_> {
        let name = clean_name(name).unwrap_or("Custom Profile");
        let existing = self.settings.button_remapping_profiles.iter().find(|profile| profile.id == id);
        match existing {
            _ if id == DEFAULT_PROFILE_ID => Ok(&self.settings),
            Some(profile) if profile.name == name => Ok(&self.settings),
            Some(_) => self.rename_remapping_profile(id, name),
            None => {
                let mappings = self.settings.button_remapping_draft.clone();
                self.add_remapping_profile(RemapProfile { id: id.into(), name: name.into(), mappings }, None)
            }
        }
    }

    pub fn remove_remapping_profile(&mut self, id: &str) -> Saved<'_> {
        let mut profiles = self.settings.button_remapping_profiles.clone();
        if id == DEFAULT_PROFILE_ID || !profiles.iter().any(|profile| profile.id == id) {
            return Ok(&self.settings);
        }
        if self.settings.selected_button_remapping_profile_id == id {
            return self.delete_remapping_profile(id);
        }
        profiles.retain(|profile| profile.id != id);
        self.update(json!({ "buttonRemappingProfiles": profiles }))
    }

    /// Removes a profile and goes back to the default mapping.
    pub fn delete_remapping_profile(&mut self, id: &str) -> Saved<'_> {
        if id == DEFAULT_PROFILE_ID {
            return Ok(&self.settings);
        }
        let mut profiles = self.settings.button_remapping_profiles.clone();
        profiles.retain(|profile| profile.id != id);
        self.update(json!({
            "selectedButtonRemappingProfileId": DEFAULT_PROFILE_ID,
            "buttonRemappingProfiles": profiles,
            "buttonRemappingDraft": RemapProfile::default().mappings,
        }))
    }

    pub fn restore_remapping_defaults(&mut self) -> Saved<'_> {
        self.update(json!({
            "selectedButtonRemappingProfileId": DEFAULT_PROFILE_ID,
            "buttonRemappingDraft": RemapProfile::default().mappings,
        }))
    }
}
