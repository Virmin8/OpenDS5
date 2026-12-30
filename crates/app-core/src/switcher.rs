// SPDX-License-Identifier: AGPL-3.0-only
//! Follows which state (weapon) a multi-state profile is in from the buttons
//! pressed. It can only guess what the game does, so the user can always
//! select a state by hand.

use crate::modifiers::InputState;
use crate::trigger_profiles::{SlotPair, StickWheel, SwitchAction, TriggerProfile};
use std::collections::BTreeSet;

const CENTER: f64 = 128.0;

/// The sector the stick points at; `None` inside the dead zone.
pub fn wheel_sector(wheel: &StickWheel, lx: u8, ly: u8) -> Option<usize> {
    let (dx, dy) = (f64::from(lx) - CENTER, f64::from(ly) - CENTER);
    if (dx * dx + dy * dy).sqrt() / CENTER * 100.0 < wheel.threshold_percent as f64 {
        return None;
    }
    // Clockwise from 12 o'clock.
    let angle = (dx.atan2(-dy) * 180.0 / std::f64::consts::PI + 360.0) % 360.0;
    let relative = (angle - wheel.angle_offset_deg as f64 + 360.0) % 360.0;
    let count = wheel.sectors.len();
    let mut boundary = 0.0;
    for index in 0..count {
        boundary += match &wheel.sector_spans_deg {
            Some(spans) => spans[index] as f64,
            None => 360.0 / count as f64,
        };
        if relative < boundary {
            return Some(index);
        }
    }
    Some(count - 1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switch {
    pub index: usize,
    pub changed: bool,
    pub menu_suspended: bool,
}

#[derive(Default)]
pub struct StateSwitcher {
    profile: Option<TriggerProfile>,
    index: usize,
    /// When the menu guard went up.
    menu_since: Option<f64>,
    previous: BTreeSet<&'static str>,
    wheel_held: bool,
    wheel_pick: Option<usize>,
}

impl StateSwitcher {
    pub fn set_profile(&mut self, profile: Option<TriggerProfile>) {
        let index = profile.as_ref().map_or(0, TriggerProfile::default_state_index);
        *self = Self { profile, index, ..Default::default() };
    }

    pub fn active_index(&self) -> usize {
        self.index
    }

    pub fn active_state_name(&self) -> Option<&str> {
        let states = self.profile.as_ref()?.states.as_ref()?;
        states.get(self.index).map(|state| state.name.as_str())
    }

    pub fn active_triggers(&self) -> Option<&SlotPair> {
        self.profile.as_ref()?.state_triggers().get(self.index).copied()
    }

    /// Whether input can change the state.
    pub fn has_rules(&self) -> bool {
        self.profile.as_ref().is_some_and(|profile| {
            let rules = profile.switching.as_ref().is_some_and(|s| !s.rules.is_empty());
            rules && profile.states.as_ref().is_some_and(|states| states.len() > 1)
        })
    }

    fn result(&self, before: usize) -> Switch {
        Switch {
            index: self.index,
            changed: self.index != before,
            menu_suspended: self.menu_since.is_some(),
        }
    }

    /// Selects a state by hand, whatever the menu guard says.
    pub fn select(&mut self, name: &str) -> Switch {
        let before = self.index;
        if let Some(index) = self.profile.as_ref().and_then(|profile| profile.state_index(name)) {
            self.index = index;
        }
        self.result(before)
    }

    pub fn update(&mut self, input: &InputState) -> Switch {
        let previous = std::mem::replace(&mut self.previous, input.buttons.clone());
        let before = self.index;
        let profile = self.profile.as_ref();
        let states = profile.and_then(|profile| profile.states.as_ref());
        let switching = profile.and_then(|profile| profile.switching.as_ref());
        let (Some(profile), Some(switching), Some(states)) = (profile, switching, states) else {
            return Switch { index: before, changed: false, menu_suspended: false };
        };
        if states.len() < 2 {
            return Switch { index: before, changed: false, menu_suspended: false };
        }
        // 0 never lifts the guard.
        let timeout = switching.menu_timeout_ms.as_ref().and_then(|timeout| timeout.as_f64());
        if let (Some(since), Some(timeout)) = (self.menu_since, timeout.filter(|ms| *ms > 0.0))
            && input.timestamp_ms - since >= timeout
        {
            self.menu_since = None;
        }

        let wheel = switching.stick_wheel.as_ref();
        if let Some(wheel) = wheel {
            if input.buttons.contains(wheel.button.as_str()) {
                self.wheel_held = true;
                let sector = wheel_sector(wheel, input.lx, input.ly);
                let name = sector.and_then(|sector| wheel.sectors[sector].as_ref());
                self.wheel_pick =
                    name.and_then(|name| profile.state_index(name)).or(self.wheel_pick);
            } else if std::mem::take(&mut self.wheel_held) {
                self.index = self.wheel_pick.take().unwrap_or(self.index);
            }
        }
        for button in input.buttons.iter().filter(|button| !previous.contains(*button)) {
            // Rules on the wheel's own button never fire.
            if wheel.is_some_and(|wheel| wheel.button == *button) {
                continue;
            }
            if switching.menu_buttons.as_ref().is_some_and(|menu| menu.iter().any(|b| b == button)) {
                self.menu_since = match self.menu_since {
                    Some(_) => None,
                    None => Some(input.timestamp_ms),
                };
                continue;
            }
            if self.menu_since.is_some() {
                continue;
            }
            let rule = switching.rules.iter().find(|rule| {
                let held = rule.with.as_ref().is_none_or(|with| input.buttons.contains(with.as_str()));
                rule.button == *button && held
            });
            match rule {
                Some(rule) if rule.action == SwitchAction::Cycle => {
                    self.index = (self.index + 1) % states.len();
                }
                Some(rule) => {
                    let index = rule.state.as_ref().and_then(|name| profile.state_index(name));
                    self.index = index.unwrap_or(self.index);
                }
                None => {}
            }
        }
        self.result(before)
    }
}
