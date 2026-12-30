// SPDX-License-Identifier: AGPL-3.0-only
//! Decides which trigger profile is active: the pinned one, or that of the
//! game running.

use crate::trigger_profiles::{DEFAULT_PROFILE_ID, MatchedBy, TriggerProfile};
use std::collections::HashSet;

const POLL_MS: u64 = 2_000;
/// A game has to run, or be gone, this long before the profile changes.
const DEBOUNCE_MS: u64 = 5_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Active {
    pub profile_id: String,
    pub matched_by: MatchedBy,
    pub matched_name: Option<String>,
}

struct Game {
    profile_id: String,
    updated_at_ms: f64,
    /// In lowercase.
    process_names: Vec<String>,
}

pub struct GameWatcher {
    /// The lowercase names of the running programs.
    running: Box<dyn FnMut() -> HashSet<String> + Send>,
    games: Vec<Game>,
    pinned: Option<String>,
    active: Active,
    /// What will be active if it stays, and since when it is.
    next: Option<(String, u64)>,
    /// When to look again; `None` while stopped.
    poll_at: Option<u64>,
}

/// These return whether another profile became active.
impl GameWatcher {
    pub fn new(running: impl FnMut() -> HashSet<String> + Send + 'static) -> Self {
        let active = Active {
            profile_id: DEFAULT_PROFILE_ID.into(),
            matched_by: MatchedBy::Default,
            matched_name: None,
        };
        Self { running: Box::new(running), games: vec![], pinned: None, active, next: None, poll_at: None }
    }

    pub fn active(&self) -> &Active {
        &self.active
    }

    pub fn set_profiles(&mut self, profiles: &[TriggerProfile]) {
        let games = profiles.iter().filter(|profile| profile.id != DEFAULT_PROFILE_ID);
        self.games = games.map(|profile| Game {
            profile_id: profile.id.clone(),
            updated_at_ms: profile.updated_at_ms.as_f64().unwrap_or(0.0),
            process_names: profile.matches.process_names.iter().map(|name| name.to_lowercase()).collect(),
        }).collect();
    }

    pub fn pin(&mut self, profile_id: Option<String>) -> bool {
        self.pinned = profile_id.clone();
        match profile_id {
            Some(profile_id) => {
                self.activate(Active { profile_id, matched_by: MatchedBy::Pin, matched_name: None })
            }
            None => self.check_now(),
        }
    }

    /// A game that runs already counts at once.
    pub fn start(&mut self, now: u64) -> bool {
        if self.poll_at.is_some() {
            return false;
        }
        self.poll_at = Some(now + POLL_MS);
        self.check_now()
    }

    pub fn stop(&mut self) {
        self.poll_at = None;
    }

    pub fn tick(&mut self, now: u64) -> bool {
        if self.poll_at.is_none_or(|at| now < at) {
            return false;
        }
        self.poll_at = Some(now + POLL_MS);
        if self.pinned.is_some() {
            return false;
        }
        let found = self.find();
        let since = match &self.next {
            Some((id, since)) if *id == found.profile_id => *since,
            _ => now,
        };
        if found.profile_id == self.active.profile_id || now - since >= DEBOUNCE_MS {
            return self.activate(found);
        }
        self.next = Some((found.profile_id, since));
        false
    }

    fn check_now(&mut self) -> bool {
        if self.pinned.is_some() {
            return false;
        }
        let found = self.find();
        self.activate(found)
    }

    /// Of several games, the one with the profile changed last.
    fn find(&mut self) -> Active {
        let running = (self.running)();
        let mut best: Option<(&Game, &String)> = None;
        for game in &self.games {
            let name = game.process_names.iter().find(|name| running.contains(*name));
            if let Some(name) = name && best.is_none_or(|(best, _)| game.updated_at_ms > best.updated_at_ms) {
                best = Some((game, name));
            }
        }
        match best {
            Some((game, name)) => Active {
                profile_id: game.profile_id.clone(),
                matched_by: MatchedBy::Process,
                matched_name: Some(name.clone()),
            },
            None => Active {
                profile_id: DEFAULT_PROFILE_ID.into(),
                matched_by: MatchedBy::Default,
                matched_name: None,
            },
        }
    }

    fn activate(&mut self, active: Active) -> bool {
        self.next = None;
        let changed = active.profile_id != self.active.profile_id;
        self.active = active;
        changed
    }
}
