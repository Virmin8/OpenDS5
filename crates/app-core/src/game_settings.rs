// SPDX-License-Identifier: AGPL-3.0-only
//! A game can have its own settings: a controller profile and a button
//! profile with the ID `game:<trigger profile>`, or a linked profile of the
//! user. This selects them while the game runs or is being edited, and the
//! user's own ones afterwards. What to go back to is kept on disk, so that a
//! crash does not make a game's settings the user's.

use crate::Result;
use crate::settings::{DEFAULT_PROFILE_ID as DEFAULT_SETTINGS_ID, game_settings_id, is_game_settings_id};
use crate::settings_store::write_json;
use crate::trigger_profiles::{DEFAULT_PROFILE_ID, EngineStatus};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AppliedBy {
    Editing,
    GameActive,
}

/// Trigger profile IDs of the game whose settings are selected, and of the
/// one being edited.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameSettingsStatus {
    pub applied_profile_id: Option<String>,
    pub applied_by: Option<AppliedBy>,
    pub editing_profile_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selections {
    pub controller_profile_id: String,
    pub button_remapping_profile_id: String,
}

pub trait Service {
    fn selections(&self) -> Selections;
    fn has_game_settings(&self, trigger_profile_id: &str) -> bool;
    /// The user's profile linked to the game; it wins over the game's own.
    fn linked_profile(&self, trigger_profile_id: &str) -> Option<String>;
    fn ensure_game_settings(&mut self, trigger_profile_id: &str, name: &str) -> Result<()>;
    fn select_controller_profile(&mut self, id: &str) -> Result<()>;
    fn select_remapping_profile(&mut self, id: &str) -> Result<()>;
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    restore: Option<Selections>,
}

pub struct GameSettings {
    path: PathBuf,
    running: Option<String>,
    editing: Option<String>,
    /// The game, and the controller profile selected for it.
    applied: Option<(String, String)>,
    /// The user's own selections, while a game's are applied.
    restore: Option<Selections>,
    /// Games opened for editing whose settings may not exist yet.
    to_ensure: Vec<(String, String)>,
    due: bool,
}

/// Changes take effect with the next `settle`, which can take a moment.
impl GameSettings {
    pub fn open(folder: &Path) -> Self {
        let path = folder.join("game-settings-state.json");
        let text = std::fs::read(&path).unwrap_or_default();
        let saved: Saved = serde_json::from_slice(&text).unwrap_or_default();
        Self {
            path,
            running: None,
            editing: None,
            applied: None,
            restore: saved.restore.map(users_own),
            to_ensure: Vec::new(),
            due: false,
        }
    }

    pub fn status(&self) -> GameSettingsStatus {
        let applied = self.applied.as_ref().map(|(game, _)| game.clone());
        GameSettingsStatus {
            applied_by: applied.as_ref().map(|_| {
                if applied == self.editing { AppliedBy::Editing } else { AppliedBy::GameActive }
            }),
            applied_profile_id: applied,
            editing_profile_id: self.editing.clone(),
        }
    }

    /// Puts the user's selections back if the app ended before it could.
    pub fn recover(&mut self, service: &mut dyn Service) -> Result<()> {
        if self.restore.is_some() && self.applied.is_none() { self.go_back(service) } else { Ok(()) }
    }

    /// Follows the engine's active game. A suspended engine changes nothing:
    /// that is only for a moment, while the game still runs.
    pub fn follow(&mut self, engine: &EngineStatus) {
        let game = Some(&engine.active_profile_id)
            .filter(|id| engine.enabled && *id != DEFAULT_PROFILE_ID);
        if game != self.running.as_ref() {
            self.running = game.cloned();
            self.due = true;
        }
    }

    /// The settings tabs now edit this game's settings.
    pub fn edit(&mut self, trigger_profile_id: &str, name: &str) {
        self.editing = Some(trigger_profile_id.into());
        self.to_ensure.push((trigger_profile_id.into(), name.into()));
        self.due = true;
    }

    pub fn stop_editing(&mut self) {
        self.due |= self.editing.take().is_some();
    }

    pub fn profile_deleted(&mut self, trigger_profile_id: &str) {
        for game in [&mut self.editing, &mut self.running] {
            self.due |= game.take_if(|game| game == trigger_profile_id).is_some();
        }
        self.due |= self.applied.as_ref().is_some_and(|(game, _)| game == trigger_profile_id);
    }

    /// After a game was linked to another profile.
    pub fn refresh(&mut self) {
        self.due = true;
    }

    /// Selects the profiles that belong to what was reported so far.
    pub fn settle(&mut self, service: &mut dyn Service) -> Result<()> {
        if !std::mem::take(&mut self.due) {
            return Ok(());
        }
        for (game, name) in std::mem::take(&mut self.to_ensure) {
            service.ensure_game_settings(&game, &name)?;
        }
        // Editing always works on the game's own settings. A game with neither
        // its own nor a linked profile leaves the selection alone.
        let own = |game: &String| (game.clone(), game_settings_id(game));
        let target = match (&self.editing, &self.running) {
            (Some(game), _) => Some(own(game)),
            (None, Some(game)) => match service.linked_profile(game) {
                Some(linked) => Some((game.clone(), linked)),
                None => service.has_game_settings(game).then(|| own(game)),
            },
            (None, None) => None,
        };
        if target == self.applied {
            return Ok(());
        }
        let Some((game, profile)) = target else { return self.go_back(service) };
        if self.applied.is_none() {
            self.set_restore(Some(users_own(service.selections())));
        }
        service.select_controller_profile(&profile)?;
        if profile == game_settings_id(&game) {
            service.select_remapping_profile(&profile)?;
        } else if let Some(restore) = &self.restore
            && is_game_settings_id(&service.selections().button_remapping_profile_id)
        {
            // From another game's own settings to a linked profile.
            service.select_remapping_profile(&restore.button_remapping_profile_id)?;
        }
        self.applied = Some((game, profile));
        Ok(())
    }

    /// Brings back the user's selections, except where the user picked
    /// something else meanwhile.
    fn go_back(&mut self, service: &mut dyn Service) -> Result<()> {
        if let Some(restore) = &self.restore {
            let now = service.selections();
            let applied = self.applied.as_ref().map(|(_, profile)| profile);
            if is_game_settings_id(&now.controller_profile_id) || applied == Some(&now.controller_profile_id) {
                service.select_controller_profile(&restore.controller_profile_id)?;
            }
            if is_game_settings_id(&now.button_remapping_profile_id) {
                service.select_remapping_profile(&restore.button_remapping_profile_id)?;
            }
        }
        self.set_restore(None);
        self.applied = None;
        Ok(())
    }

    fn set_restore(&mut self, restore: Option<Selections>) {
        self.restore = restore;
        let saved = Saved { restore: self.restore.clone() };
        if let Err(error) = write_json(&self.path, &saved) {
            log::warn!("Saving the profile selection failed: {error}");
        }
    }
}

/// Going back never means going to another game's settings.
fn users_own(mut selections: Selections) -> Selections {
    for id in [&mut selections.controller_profile_id, &mut selections.button_remapping_profile_id] {
        if is_game_settings_id(id) {
            *id = DEFAULT_SETTINGS_ID.into();
        }
    }
    selections
}
