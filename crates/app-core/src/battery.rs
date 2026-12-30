// SPDX-License-Identifier: AGPL-3.0-only
//! Play time left, learned from how long each battery step lasts.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// The controller reports its battery in steps of 10%.
const STEP_PERCENT: f64 = 10.0;
/// Steps outside this are not normal play: a reconnect, or left idle.
const STEP_MINUTES: std::ops::RangeInclusive<f64> = 3.0..=240.0;
/// How quickly the learned rate follows new steps.
const LEARN_WEIGHT: f64 = 0.3;
const FILE: &str = "battery-stats.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Learned {
    pub minutes_per_step: Option<f64>,
    pub steps: f64,
}

impl Learned {
    pub fn load(user_data: &Path) -> Self {
        let text = std::fs::read(user_data.join(FILE)).unwrap_or_default();
        let learned: Self = serde_json::from_slice(&text).unwrap_or_default();
        if learned.minutes_per_step.is_some_and(|minutes| minutes > 0.0) { learned } else { Self::default() }
    }

    pub fn save(&self, user_data: &Path) -> std::io::Result<()> {
        let mut text = serde_json::to_vec(self)?;
        text.push(b'\n');
        crate::settings_store::write_file(&user_data.join(FILE), &text)
    }
}

/// The battery level while playing; `None` when charging or disconnected.
pub type Reading = Option<u8>;

#[derive(Default)]
pub struct BatteryEstimator {
    learned: Learned,
    level: Reading,
    /// When the current level began, if its start was seen.
    since: Option<u64>,
}

impl BatteryEstimator {
    pub fn new(learned: Learned) -> Self {
        Self { learned, ..Self::default() }
    }

    pub fn learned(&self) -> Learned {
        self.learned
    }

    /// Returns whether something was learned.
    pub fn update(&mut self, reading: Reading, now: u64) -> bool {
        let previous = self.level;
        self.level = reading;
        let (Some(previous), Some(percent)) = (previous, reading) else {
            self.since = None;
            return false;
        };
        if percent == previous {
            return false;
        }
        // After charging, when this level began is unknown.
        let since = std::mem::replace(&mut self.since, (percent < previous).then_some(now));
        let Some(since) = since.filter(|_| percent < previous) else { return false };
        let steps = crate::js::round(f64::from(previous - percent) / STEP_PERCENT).max(1.0);
        let minutes = minutes_between(since, now) / steps;
        if !STEP_MINUTES.contains(&minutes) {
            return false;
        }
        let average = self.learned.minutes_per_step;
        self.learned = Learned {
            minutes_per_step: Some(average.map_or(minutes, |average| average + LEARN_WEIGHT * (minutes - average))),
            steps: self.learned.steps + 1.0,
        };
        true
    }

    /// Minutes of play left, when there is something to go on.
    pub fn minutes_left(&self, reading: Reading, now: u64) -> Option<u32> {
        let (percent, per_step) = (reading?, self.learned.minutes_per_step?);
        let elapsed = self.since.map_or(0.0, |since| minutes_between(since, now));
        let left = f64::from(percent) / STEP_PERCENT * per_step - elapsed.min(per_step);
        Some(crate::js::round(left).max(0.0) as u32)
    }
}

fn minutes_between(from: u64, to: u64) -> f64 {
    to.saturating_sub(from) as f64 / 60_000.0
}

/// "about 3 h", "about 40 min", "under 10 min".
pub fn format_time_left(minutes: u32) -> String {
    let round = |n: f64| crate::js::round(n);
    let hours = f64::from(minutes) / 60.0;
    match minutes {
        0..10 => "under 10 min".into(),
        10..60 => format!("about {} min", round(f64::from(minutes) / 5.0) * 5.0),
        60..180 => format!("about {} h", round(hours * 2.0) / 2.0),
        _ => format!("about {} h", round(hours)),
    }
}
