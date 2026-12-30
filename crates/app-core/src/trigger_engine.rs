// SPDX-License-Identifier: AGPL-3.0-only
//! Keeps the triggers as the active profile wants them.

use crate::Result;
use crate::game_watcher::GameWatcher;
use crate::modifiers::{InputState, ModifierEvaluator, Resolved};
use crate::profile_store::ProfileStore;
use crate::switcher::StateSwitcher;
use crate::trigger_profiles::{Effect, EngineStatus, Slot, SlotPair, TriggerProfile};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Often enough for the interface's live view of the stick.
const STICK_SAMPLE_MS: u64 = 33;
/// Relaxes one trigger while the other keeps its effect.
const NO_FORCE: Effect = Effect::Feedback { start_percent: 0, force_percent: 0 };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trigger {
    L2,
    R2,
}

/// Where the effects go: the controller.
pub trait Sink {
    fn apply(&mut self, effect: &Effect, trigger: Trigger) -> Result<()>;
    fn reset(&mut self) -> Result<()>;
}

/// Unsaved effects from the editor; `None` leaves that trigger loose.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Draft {
    pub l2: Option<Slot>,
    pub r2: Option<Slot>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StickSample {
    pub lx: u8,
    pub ly: u8,
    pub buttons: BTreeSet<&'static str>,
}

/// Triggers with their modifiers' timing.
struct Playing {
    triggers: SlotPair,
    evaluator: ModifierEvaluator,
}

impl Playing {
    fn new(triggers: SlotPair) -> Self {
        let mut evaluator = ModifierEvaluator::default();
        evaluator.set_triggers(Some(triggers.clone()));
        Self { triggers, evaluator }
    }
}

pub struct TriggerEngine {
    pub store: ProfileStore,
    watcher: GameWatcher,
    switcher: StateSwitcher,
    active: Option<Playing>,
    /// Replaces the active profile while the user edits.
    draft: Option<Playing>,
    enabled: bool,
    suspended: bool,
    applied: Resolved,
    /// The base effects have to be written.
    bases_due: bool,
    /// Effects to write after them, from the input.
    wanted: Option<Resolved>,
    sampled_at: u64,
}

impl TriggerEngine {
    pub fn new(store: ProfileStore, mut watcher: GameWatcher) -> Self {
        watcher.set_profiles(&store.list());
        Self {
            store,
            watcher,
            switcher: StateSwitcher::default(),
            active: None,
            draft: None,
            enabled: false,
            suspended: false,
            applied: Resolved::default(),
            bases_due: false,
            wanted: None,
            sampled_at: 0,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn status(&self) -> EngineStatus {
        let active = self.watcher.active().clone();
        EngineStatus {
            enabled: self.enabled,
            suspended: self.suspended,
            active_profile_id: active.profile_id,
            matched_by: active.matched_by,
            matched_name: active.matched_name,
            active_state_name: self.switcher.active_state_name().map(str::to_owned),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool, now: u64, sink: &mut dyn Sink) -> Result<()> {
        if self.enabled == enabled {
            return Ok(());
        }
        self.enabled = enabled;
        if enabled {
            self.watcher.start(now);
            self.load_active();
            return self.flush(sink);
        }
        self.watcher.stop();
        self.play(None);
        self.draft = None;
        self.reset(sink)
    }

    /// Leaves the triggers alone until `resume`, for tests of single effects.
    pub fn suspend(&mut self, sink: &mut dyn Sink) -> Result<()> {
        if self.suspended {
            return Ok(());
        }
        self.suspended = true;
        self.draft = None;
        self.reset(sink)
    }

    pub fn resume(&mut self, sink: &mut dyn Sink) -> Result<()> {
        self.bases_due |= self.suspended;
        self.suspended = false;
        self.flush(sink)
    }

    /// Plays unsaved effects until cleared with `None`.
    pub fn set_draft(&mut self, draft: Option<Draft>, sink: &mut dyn Sink) -> Result<()> {
        if !self.enabled || self.suspended {
            return Ok(());
        }
        let had_draft = self.draft.is_some();
        self.draft = draft.map(|draft| Playing::new(SlotPair {
            l2: draft.l2.unwrap_or_default(),
            r2: draft.r2.unwrap_or_default(),
        }));
        self.bases_due |= had_draft || self.draft.is_some();
        self.flush(sink)
    }

    pub fn pin(&mut self, profile_id: Option<String>, sink: &mut dyn Sink) -> Result<()> {
        if self.watcher.pin(profile_id) {
            self.load_active();
        }
        self.flush(sink)
    }

    /// After a profile was changed, added or deleted.
    pub fn refresh_profiles(&mut self, sink: &mut dyn Sink) -> Result<()> {
        self.watcher.set_profiles(&self.store.list());
        if self.active.is_some() {
            self.load_active();
        }
        self.flush(sink)
    }

    /// Selects a state by hand, for when switching guessed wrong.
    pub fn select_state(&mut self, name: &str, sink: &mut dyn Sink) -> Result<()> {
        if self.switcher.select(name).changed {
            self.play_state();
        }
        self.flush(sink)
    }

    /// Looks for games now and then.
    pub fn tick(&mut self, now: u64, sink: &mut dyn Sink) -> Result<()> {
        if self.watcher.tick(now) {
            self.load_active();
        }
        self.flush(sink)
    }

    /// Takes one input report. Its effects are written by the next `flush`,
    /// so that a slow link only gets the latest ones.
    pub fn input(&mut self, input: &InputState, now: u64) -> Option<StickSample> {
        let sample = (now.saturating_sub(self.sampled_at) >= STICK_SAMPLE_MS).then(|| {
            self.sampled_at = now;
            StickSample { lx: input.lx, ly: input.ly, buttons: input.buttons.clone() }
        });
        if !self.enabled || self.suspended {
            return sample;
        }
        // The state stays while the user edits one.
        let may_switch = self.draft.is_none() && self.active.is_some() && self.switcher.has_rules();
        if may_switch && self.switcher.update(input).changed {
            self.play_state();
        }
        if let Some(playing) = self.draft.as_mut().or(self.active.as_mut()) {
            let SlotPair { l2, r2 } = &playing.triggers;
            if !l2.modifiers.is_empty() || !r2.modifiers.is_empty() {
                self.wanted = Some(playing.evaluator.update(input));
            }
        }
        sample
    }

    /// Writes the effects that changed.
    pub fn flush(&mut self, sink: &mut dyn Sink) -> Result<()> {
        let bases_due = std::mem::take(&mut self.bases_due);
        let wanted = self.wanted.take();
        if !self.enabled || self.suspended {
            return Ok(());
        }
        if bases_due {
            let playing = self.draft.as_ref().or(self.active.as_ref());
            let bases = playing.map_or_else(Resolved::default, |playing| Resolved {
                l2: playing.triggers.l2.base.clone(),
                r2: playing.triggers.r2.base.clone(),
            });
            self.write(bases, sink)?;
        }
        wanted.map_or(Ok(()), |wanted| self.write(wanted, sink))
    }

    fn load_active(&mut self) {
        if self.enabled {
            let profile = self.store.get(&self.watcher.active().profile_id);
            self.play(profile);
        }
    }

    fn play(&mut self, profile: Option<TriggerProfile>) {
        self.switcher.set_profile(profile);
        self.play_state();
    }

    /// Starts the effects of the switcher's state.
    fn play_state(&mut self) {
        self.active = self.switcher.active_triggers().cloned().map(Playing::new);
        self.bases_due = true;
        self.wanted = None;
    }

    fn write(&mut self, wanted: Resolved, sink: &mut dyn Sink) -> Result<()> {
        if wanted == Resolved::default() {
            return if self.applied == wanted { Ok(()) } else { self.reset(sink) };
        }
        let triggers = [
            (Trigger::L2, wanted.l2, &mut self.applied.l2),
            (Trigger::R2, wanted.r2, &mut self.applied.r2),
        ];
        for (trigger, wanted, applied) in triggers {
            if wanted != *applied {
                sink.apply(wanted.as_ref().unwrap_or(&NO_FORCE), trigger)?;
                *applied = wanted;
            }
        }
        Ok(())
    }

    fn reset(&mut self, sink: &mut dyn Sink) -> Result<()> {
        sink.reset()?;
        self.applied = Resolved::default();
        Ok(())
    }
}
