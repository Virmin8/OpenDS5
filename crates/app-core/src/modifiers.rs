// SPDX-License-Identifier: AGPL-3.0-only
//! Picks each trigger's effect from the controller input: a profile's base
//! effect, or that of a modifier whose condition holds.

use crate::trigger_profiles::{Effect, Slot, SlotPair};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};

const FULL_PULL: u8 = 250;
const PRESSED: u8 = 128;
const RAPID_FIRE_WINDOW_MS: f64 = 1000.0;
const DEFAULT_PRESSES: f64 = 3.0;

#[derive(Clone, Debug, PartialEq)]
pub struct InputState {
    pub timestamp_ms: f64,
    pub l2: u8,
    pub r2: u8,
    /// Left stick, 128 in the middle.
    pub lx: u8,
    pub ly: u8,
    pub buttons: BTreeSet<&'static str>,
}

/// Timing of one trigger.
#[derive(Default)]
struct Timing {
    /// Since when each modifier's hold condition has been met, by its index;
    /// their thresholds differ.
    held_since: HashMap<usize, f64>,
    last: u8,
    presses: VecDeque<f64>,
}

impl Timing {
    fn track(&mut self, value: u8, now: f64) {
        if value >= PRESSED && self.last < PRESSED {
            self.presses.push_back(now);
        }
        self.presses.retain(|at| now - at <= RAPID_FIRE_WINDOW_MS);
        self.last = value;
    }

    fn holds(&mut self, index: usize, when: &Map<String, Value>, value: u8, input: &InputState) -> bool {
        let number = |key: &str, default: f64| {
            when.get(key).and_then(Value::as_f64).unwrap_or(default)
        };
        let text = |key: &str| when.get(key).and_then(Value::as_str).unwrap_or_default();
        if text("source") != "input" {
            return false;
        }
        match text("condition") {
            "trigger-held-over" => {
                if f64::from(value) < number("threshold", PRESSED.into()) {
                    self.held_since.remove(&index);
                    return false;
                }
                let since = *self.held_since.entry(index).or_insert(input.timestamp_ms);
                input.timestamp_ms - since >= number("ms", 0.0)
            }
            "trigger-full-pull" => value >= FULL_PULL,
            "button-held" => input.buttons.contains(text("button")),
            "rapid-fire" => self.presses.len() as f64 >= number("pressesPerSecond", DEFAULT_PRESSES),
            _ => false,
        }
    }

    /// Checks every modifier, so that hold timers keep running, and takes the
    /// one with the longest hold; the first wins a tie. That lets several
    /// hold modifiers escalate.
    fn resolve(&mut self, slot: &Slot, value: u8, input: &InputState) -> Option<Effect> {
        let mut best: Option<(f64, &Effect)> = None;
        for (index, modifier) in slot.modifiers.iter().enumerate() {
            if !self.holds(index, &modifier.when, value, input) {
                continue;
            }
            let hold = match modifier.when.get("condition").and_then(Value::as_str) {
                Some("trigger-held-over") => {
                    modifier.when.get("ms").and_then(Value::as_f64).unwrap_or(0.0)
                }
                _ => 0.0,
            };
            if hold > best.map_or(-1.0, |(hold, _)| hold) {
                best = Some((hold, &modifier.effect));
            }
        }
        best.map(|(_, effect)| effect).or(slot.base.as_ref()).cloned()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    pub l2: Option<Effect>,
    pub r2: Option<Effect>,
}

#[derive(Default)]
pub struct ModifierEvaluator {
    triggers: Option<SlotPair>,
    l2: Timing,
    r2: Timing,
}

impl ModifierEvaluator {
    pub fn set_triggers(&mut self, triggers: Option<SlotPair>) {
        *self = Self { triggers, ..Default::default() };
    }

    pub fn update(&mut self, input: &InputState) -> Resolved {
        self.l2.track(input.l2, input.timestamp_ms);
        self.r2.track(input.r2, input.timestamp_ms);
        let Some(triggers) = &self.triggers else { return Resolved::default() };
        Resolved {
            l2: self.l2.resolve(&triggers.l2, input.l2, input),
            r2: self.r2.resolve(&triggers.r2, input.r2, input),
        }
    }
}
