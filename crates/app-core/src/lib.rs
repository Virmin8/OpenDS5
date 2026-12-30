// SPDX-License-Identifier: AGPL-3.0-only
//! The OpenDS5 app without its window. Types that reach the interface
//! serialize exactly as the interface's TypeScript types expect.

pub mod artwork;
pub mod audio_blocks;
pub mod backup;
pub mod battery;
pub mod bridge;
pub mod command;
pub mod game_settings;
pub mod game_watcher;
pub mod http;
pub mod input_reader;
pub mod installed_games;
pub mod js;
pub mod keys;
pub mod library;
#[cfg(target_os = "linux")]
pub mod linux_audio;
pub mod modifiers;
pub mod pairing;
pub mod processes;
pub mod profile_store;
pub mod protocol;
pub mod settings;
pub mod settings_store;
pub mod setup;
pub mod signal;
pub mod sound;
pub mod steam_input;
pub mod support;
pub mod switcher;
pub mod time;
pub mod tray;
pub mod trigger_engine;
pub mod trigger_profiles;
pub mod update;
pub mod vds;
pub mod window_state;
#[cfg(any(windows, test))]
pub mod windows;

/// Failures that only need telling: their text is for the user or the log.
pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Result<T> = std::result::Result<T, Error>;
