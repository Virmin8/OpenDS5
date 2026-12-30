// SPDX-License-Identifier: AGPL-3.0-only
//! Decides when a weak Bluetooth link deserves a notification: weak for a
//! whole minute, once until it was good for a minute, and rarely.

/// Below this haptics and audio may stutter.
const WEAK_DBM: i8 = -22;
const SUSTAIN_MS: u64 = 60_000;
const REPEAT_MS: u64 = 15 * 60_000;

#[derive(Default)]
pub struct SignalWatch {
    weak_since: Option<u64>,
    good_since: Option<u64>,
    /// Warned, and not good again since.
    warned: bool,
    last_warning: Option<u64>,
}

impl SignalWatch {
    /// `dbm` is `None` without a controller. Returns whether to warn now.
    pub fn update(&mut self, dbm: Option<i8>, now: u64) -> bool {
        let Some(dbm) = dbm else {
            (self.weak_since, self.good_since) = (None, None);
            return false;
        };
        if dbm >= WEAK_DBM {
            self.weak_since = None;
            if now - *self.good_since.get_or_insert(now) >= SUSTAIN_MS {
                self.warned = false;
            }
            return false;
        }
        self.good_since = None;
        let weak_for = now - *self.weak_since.get_or_insert(now);
        let rested = self.last_warning.is_none_or(|last| now - last >= REPEAT_MS);
        let warn = !self.warned && weak_for >= SUSTAIN_MS && rested;
        if warn {
            self.warned = true;
            self.last_warning = Some(now);
        }
        warn
    }
}
