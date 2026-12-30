// SPDX-License-Identifier: AGPL-3.0-only
//! What differs between the systems.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

use std::sync::mpsc::{Sender, channel};
use std::thread;

/// Does things in order, away from the thread that asks.
struct Worker(Sender<Box<dyn FnOnce() + Send>>);

impl Worker {
    fn new() -> Self {
        let (sender, work) = channel::<Box<dyn FnOnce() + Send>>();
        thread::spawn(move || work.iter().for_each(|work| work()));
        Self(sender)
    }

    fn run(&self, work: impl FnOnce() + Send + 'static) {
        if self.0.send(Box::new(work)).is_err() {
            log::warn!("A worker has ended.");
        }
    }
}
