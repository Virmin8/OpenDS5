// SPDX-License-Identifier: AGPL-3.0-only
//! The controller logic: one thread owns the bridge, the trigger profiles
//! and the games' settings. Everyone else sends it work.

use crate::computer::Computer;
use app_core::artwork::Artwork;
use app_core::bridge::{AudioHapticsEvent, Bridge};
use app_core::game_settings::{GameSettings, GameSettingsStatus, Service};
use app_core::modifiers::InputState;
use app_core::settings::ControllerProfile;
use app_core::settings_store::SettingsStore;
use app_core::time::now_ms;
use app_core::trigger_engine::{Draft, StickSample, TriggerEngine};
use app_core::trigger_profiles::{DEFAULT_PROFILE_ID, EngineStatus, MatchedBy, TriggerProfile};
use app_core::Result;
use app_core::game_watcher::GameWatcher;
use app_core::profile_store::{EngineState, ProfileStore};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::Duration;

const IDLE: Duration = Duration::from_millis(500);
const INPUT_RETRY: Duration = Duration::from_secs(5);

/// News for the interface.
pub enum Event {
    Snapshot(Value),
    Engine(EngineStatus),
    Games(GameSettingsStatus),
    Stick(StickSample),
    /// A notification.
    Toast(String),
}

enum Message {
    Run(Box<dyn FnOnce(&mut Core) + Send>),
    Input(InputState),
    AudioHaptics(AudioHapticsEvent),
    Stop(Sender<()>),
}

pub struct Core {
    pub bridge: Bridge<Computer>,
    pub engine: TriggerEngine,
    pub games: GameSettings,
    artwork: Arc<Artwork>,
    news: Box<dyn FnMut(Event) + Send>,
    shown_engine: Option<EngineStatus>,
    shown_games: Option<GameSettingsStatus>,
    /// The bridge waits until the driver is set up.
    pub running: bool,
}

/// Which files and socket to use.
pub struct Places {
    pub user_data: PathBuf,
    pub socket: String,
    /// vdsd rather than a Pico.
    pub vdsd: bool,
}

fn warn(what: &str, result: Result<()>) {
    if let Err(error) = result {
        log::warn!("{what} failed: {error}");
    }
}

fn text(args: &[Value], index: usize) -> &str {
    args.get(index).and_then(Value::as_str).unwrap_or_default()
}

/// Selects the profile to start with, before anything reaches the controller.
pub fn open_settings(user_data: &Path) -> SettingsStore {
    let mut store = SettingsStore::open(user_data);
    let id = store.get().startup_controller_profile_id.clone();
    let exists = |profile: &ControllerProfile| profile.id == id;
    if !id.is_empty() && store.get().controller_profiles.iter().any(exists)
        && let Err(error) = store.select_controller_profile(&id)
    {
        log::warn!("Selecting the startup profile failed: {error}");
    }
    store
}

impl Core {
    fn new(places: &Places, computer: Computer, artwork: Arc<Artwork>, news: Box<dyn FnMut(Event) + Send>) -> Result<Self> {
        let user_data = &places.user_data;
        let mut bridge = Bridge::new(computer, open_settings(user_data), user_data, places.vdsd);
        let profiles = ProfileStore::open(user_data.join("trigger-profiles"))?;
        let restored = profiles.load_engine_state();
        let watcher = GameWatcher::new(|| app_core::processes::names(app_core::processes::running(false)));
        let mut engine = TriggerEngine::new(profiles, watcher);
        let mut games = GameSettings::open(user_data);
        warn("Restoring the settings from before a game", games.recover(&mut bridge));
        if restored.pinned_profile_id.is_some() {
            warn("Restoring the pinned profile", engine.pin(restored.pinned_profile_id, &mut bridge));
        }
        // Without a controller, this only fails to write to it.
        if restored.enabled && let Err(error) = engine.set_enabled(true, now_ms(), &mut bridge) {
            log::info!("The trigger profiles wait for the controller: {error}");
        }
        Ok(Self { bridge, engine, games, artwork, news, shown_engine: None, shown_games: None, running: false })
    }

    /// Follows up on what just happened and tells the interface.
    fn publish(&mut self) {
        let engine = self.engine.status();
        self.games.follow(&engine);
        warn("Applying a game's settings", self.games.settle(&mut self.bridge));
        if self.shown_engine.as_ref() != Some(&engine) {
            self.shown_engine = Some(engine.clone());
            (self.news)(Event::Engine(engine));
        }
        let games = self.games.status();
        if self.shown_games.as_ref() != Some(&games) {
            self.shown_games = Some(games.clone());
            (self.news)(Event::Games(games));
        }
        if let Some(snapshot) = self.bridge.changed_snapshot() {
            (self.news)(Event::Snapshot(snapshot));
        }
        for toast in std::mem::take(&mut self.bridge.toasts) {
            (self.news)(Event::Toast(toast));
        }
    }

    fn game_settings_status(&mut self) -> Result<Value> {
        self.games.settle(&mut self.bridge)?;
        Ok(json!(self.games.status()))
    }

    pub fn refresh_profiles(&mut self) {
        warn("Applying the trigger profiles", self.engine.refresh_profiles(&mut self.bridge));
    }

    /// What `engine.status()` says, also for the next launch.
    fn save_engine_state(&self) -> Result<Value> {
        let status = self.engine.status();
        self.engine.store.save_engine_state(&EngineState {
            enabled: status.enabled,
            pinned_profile_id: (status.matched_by == MatchedBy::Pin).then(|| status.active_profile_id.clone()),
        })?;
        Ok(json!(status))
    }

    /// A deleted game takes its settings and cover along.
    fn forget_game(&mut self, id: &str) -> Result<()> {
        let engine = self.engine.status();
        if engine.matched_by == MatchedBy::Pin && engine.active_profile_id == id {
            warn("Unpinning the deleted profile", self.engine.pin(None, &mut self.bridge));
            self.save_engine_state()?;
        }
        self.refresh_profiles();
        self.games.profile_deleted(id);
        self.games.settle(&mut self.bridge)?;
        if self.bridge.settings().game_profile_links.contains_key(id) {
            self.bridge.link_game(id, None)?;
        }
        self.bridge.remove_game_settings(id)?;
        self.artwork.remove(id);
        Ok(())
    }

    fn save_profile(&mut self, profile: Value) -> Result<TriggerProfile> {
        let saved = self.engine.store.save(profile, now_ms())?;
        self.refresh_profiles();
        if self.bridge.has_game_settings(&saved.id) {
            self.bridge.ensure_game_settings(&saved.id, &saved.name)?;
        }
        Ok(saved)
    }

    /// Answers the interface. `None` when this is not for the controller
    /// logic.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Option<Value>> {
        let on = args.first() == Some(&Value::Bool(true));
        let id = text(args, 0);
        let result = match name {
            "getStatus" => Ok(self.bridge.snapshot()),
            "getDiagnostics" => Ok(self.bridge.snapshot()["diagnostics"].take()),
            "testNotification" => {
                self.bridge.toasts.push("Notifications are working.".into());
                Ok(self.bridge.snapshot())
            }

            "listTriggerProfiles" => Ok(json!(self.engine.store.list())),
            "saveTriggerProfile" => {
                self.save_profile(args.first().cloned().unwrap_or_default()).map(|profile| json!(profile))
            }
            "deleteTriggerProfile" => {
                let deleted = self.engine.store.delete(id)?;
                if deleted { self.forget_game(id)? }
                Ok(json!(deleted))
            }
            // The effects can stay as an ordinary trigger profile.
            "deleteGameProfile" => {
                let Some(mut profile) = self.engine.store.get(id) else { return Ok(Some(json!(false))) };
                let was_game = profile.meta.as_mut().is_some_and(|meta| meta.game.take().is_some());
                if args.get(1) == Some(&Value::Bool(true)) && was_game {
                    let mut profile = json!(profile);
                    if profile["meta"].as_object().is_some_and(|meta| meta.is_empty())
                        && let Some(profile) = profile.as_object_mut()
                    {
                        profile.shift_remove("meta");
                    }
                    self.engine.store.save(profile, now_ms())?;
                } else {
                    self.engine.store.delete(id)?;
                }
                self.forget_game(id)?;
                Ok(json!(true))
            }

            "getGameSettingsStatus" => Ok(json!(self.games.status())),
            "enterGameSettingsScope" => {
                let game = self.engine.store.get(id).filter(|profile| profile.id != DEFAULT_PROFILE_ID);
                if let Some(game) = game {
                    self.games.edit(&game.id, &game.name);
                }
                self.game_settings_status()
            }
            "exitGameSettingsScope" => {
                self.games.stop_editing();
                self.game_settings_status()
            }
            "setGameProfileLink" => {
                self.bridge.link_game(id, args.get(1).and_then(Value::as_str))?;
                self.games.refresh();
                self.games.settle(&mut self.bridge)?;
                Ok(self.bridge.snapshot())
            }

            "getTriggerProfileEngineStatus" => Ok(json!(self.engine.status())),
            "setTriggerProfilesEnabled" => {
                self.engine.set_enabled(on, now_ms(), &mut self.bridge)?;
                self.save_engine_state()
            }
            "pinTriggerProfile" => {
                let id = args.first().and_then(Value::as_str).map(str::to_owned);
                warn("Applying the pinned profile", self.engine.pin(id, &mut self.bridge));
                self.save_engine_state()
            }
            "selectTriggerProfileState" => {
                self.engine.select_state(id, &mut self.bridge)?;
                Ok(json!(self.engine.status()))
            }
            "previewTriggerProfileDraft" => {
                let draft = Option::<Draft>::deserialize(args.first().unwrap_or(&Value::Null))?;
                self.engine.set_draft(draft, &mut self.bridge)?;
                Ok(json!(self.engine.status()))
            }

            // Single effects take the triggers from the profiles.
            "testAdaptiveTriggers" | "previewAdaptiveTriggerEffect" => {
                self.engine.suspend(&mut self.bridge)?;
                self.bridge_call(name, args)
            }
            "setAdaptiveTriggersEnabled" => {
                if !on { self.engine.suspend(&mut self.bridge)? }
                self.bridge.call(name, args)?;
                if on { self.engine.resume(&mut self.bridge)? }
                Ok(self.bridge.snapshot())
            }
            "resetAdaptiveTriggers" => {
                self.bridge.call(name, args)?;
                self.engine.resume(&mut self.bridge)?;
                Ok(self.bridge.snapshot())
            }

            _ => return Ok(self.bridge.call(name, args)?.then(|| self.bridge.snapshot())),
        };
        result.map(Some)
    }

    fn bridge_call(&mut self, name: &str, args: &[Value]) -> Result<Value> {
        self.bridge.call(name, args)?;
        Ok(self.bridge.snapshot())
    }

    /// Imports a file; the name of the profile it became.
    pub fn import(&mut self, file: &Path) -> Result<String> {
        use app_core::{profile_store::read_for_import, trigger_profiles::Source};
        let profile = read_for_import(file)?;
        Ok(self.engine.store.import(&profile, Source::Import, None, now_ms())?.name)
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Run(work) => work(self),
            Message::Input(input) => {
                if let Some(sample) = self.engine.input(&input, now_ms()) {
                    (self.news)(Event::Stick(sample));
                }
            }
            Message::AudioHaptics(event) => self.bridge.audio_haptics_event(event),
            Message::Stop(_) => {}
        }
    }

    fn run(mut self, messages: Receiver<Message>, reads_input: &AtomicBool) {
        loop {
            let wait = if self.running {
                IDLE.min(Duration::from_millis(self.bridge.next_tick().saturating_sub(now_ms())))
            } else {
                IDLE
            };
            let first = match messages.recv_timeout(wait) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // Everything that waits, so that a burst of input costs one write.
            for message in first.into_iter().chain(messages.try_iter().take(64)) {
                if let Message::Stop(done) = message {
                    warn("Releasing the triggers", self.engine.set_enabled(false, now_ms(), &mut self.bridge));
                    self.bridge.close();
                    let _ = done.send(());
                    return;
                }
                self.handle(message);
            }
            if self.running {
                self.bridge.tick();
            }
            if let Err(error) = self.engine.tick(now_ms(), &mut self.bridge) {
                log::debug!("The trigger effects did not reach the controller: {error}");
            }
            self.publish();
            reads_input.store(self.running && self.engine.enabled(), Ordering::Relaxed);
        }
    }
}

/// Sends work to the [`Core`].
#[derive(Clone)]
pub struct Backend {
    messages: Sender<Message>,
}

fn read_input(messages: &Sender<Message>, wanted: &AtomicBool) {
    loop {
        thread::sleep(if wanted.load(Ordering::Relaxed) { INPUT_RETRY } else { IDLE });
        while wanted.load(Ordering::Relaxed) {
            let read = app_core::input_reader::read(&|| !wanted.load(Ordering::Relaxed), |input| {
                // Nobody is left to tell when the app ends.
                let _ = messages.send(Message::Input(input.clone()));
            });
            if let Err(error) = read {
                log::debug!("Reading the controller's input ended: {error}");
                break;
            }
        }
    }
}

impl Backend {
    pub fn start(places: &Places, artwork: Arc<Artwork>, news: impl FnMut(Event) + Send + 'static) -> Result<Self> {
        let (messages, inbox) = channel();
        let events = messages.clone();
        let computer = Computer::new(places, move |event| {
            let _ = events.send(Message::AudioHaptics(event));
        });
        let core = Core::new(places, computer, artwork, Box::new(news))?;
        let reads_input = Arc::new(AtomicBool::new(false));
        let (input, wanted) = (messages.clone(), reads_input.clone());
        thread::Builder::new().name("input".into()).spawn(move || read_input(&input, &wanted))?;
        thread::Builder::new().name("backend".into()).spawn(move || core.run(inbox, &reads_input))?;
        Ok(Self { messages })
    }

    /// Runs in the order sent.
    pub fn send(&self, work: impl FnOnce(&mut Core) + Send + 'static) {
        if self.messages.send(Message::Run(Box::new(work))).is_err() {
            log::warn!("The backend has ended.");
        }
    }

    pub fn ask<T: Send + 'static>(&self, work: impl FnOnce(&mut Core) -> T + Send + 'static) -> Result<T> {
        let (sender, answer) = channel();
        self.send(move |core| {
            let _ = sender.send(work(core));
        });
        answer.recv().map_err(|_| "OpenDS5 is closing.".into())
    }

    /// Saves settings that only the app itself uses.
    pub fn save(&self, settings: Value) {
        self.send(move |core| warn("Saving the settings", core.bridge.save(settings)));
    }

    /// Lets go of the controller. Does not wait forever for vdsd.
    pub fn stop(&self) {
        let (done, stopped) = channel();
        if self.messages.send(Message::Stop(done)).is_ok() {
            let _ = stopped.recv_timeout(Duration::from_secs(5));
        }
    }
}

/// `value` as a game's name to compare: only its letters and digits.
pub fn plain_name(value: &str) -> String {
    value.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect()
}

/// The file name to suggest for a profile.
pub fn export_name(name: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let mut file = String::new();
    let mut replaced = false;
    for c in name.chars() {
        if allowed(c) {
            file.push(c);
        } else if !replaced {
            file.push('-');
        }
        replaced = !allowed(c);
    }
    file + ".json"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(export_name("Director's Cut (2) é!"), "Director-s-Cut-2-.json");
        assert_eq!(plain_name("DIRECTOR'S Cut™"), "directorscut");
    }
}
