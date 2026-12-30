// SPDX-License-Identifier: AGPL-3.0-only
//! Answers the interface's calls; `app/src/preload.ts` lists them all.

use crate::app::{self, App, Handle};
use crate::core::{export_name, plain_name};
use crate::{computer, window};
use app_core::artwork::{self, Game};
use app_core::installed_games::{self, Cover};
use app_core::pairing::{Outcome, Stage, Steps, pair_new};
use app_core::support::Report;
use app_core::time::{iso, now_ms};
use app_core::trigger_profiles::Source;
use app_core::update::{RELEASES_PAGE, State};
use app_core::vds::{BluetoothMode, Status, TraceScope};
use app_core::{Result, backup, http, js, library, setup};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::Manager;
use tauri::ipc::{Invoke, InvokeBody};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder, MessageDialogButtons};

const LOG_TAIL: usize = 80;
const MAX_LISTENING: Duration = Duration::from_secs(30);
/// Pages the interface may open in the browser.
const PAGES: [&str; 4] = [
    "https://github.com/virmin8/opends5",
    "https://github.com/lordvicky/opends5",
    "https://github.com/sundaymoments",
    "https://github.com/hurryman2212/vds",
];

#[derive(Deserialize)]
struct Request {
    channel: String,
    #[serde(default)]
    args: Vec<Value>,
}

/// Passes each call on in the order it came. The controller logic answers
/// one after the other, everything slower on its own thread.
pub fn handle(invoke: Invoke) -> bool {
    let Invoke { message, resolver, .. } = invoke;
    let request = match message.payload() {
        InvokeBody::Json(body) if message.command() == "call" => Request::deserialize(body),
        _ => return false,
    };
    let Request { channel, args } = match request {
        Ok(request) => request,
        Err(error) => {
            resolver.reject(error.to_string());
            return true;
        }
    };
    let app = message.webview_ref().app_handle().clone();
    let answer = move |result: Result<Value>| match result {
        Ok(value) => resolver.resolve(value),
        Err(error) => {
            log::info!("{error}");
            resolver.reject(error.to_string());
        }
    };
    let Some(shared) = app.try_state::<App>() else {
        answer(Err("OpenDS5 is still starting.".into()));
        return true;
    };
    match channel.strip_prefix("bridge:") {
        Some(name) if !JOBS.contains(&name) => {
            let name = name.to_owned();
            shared.backend.send(move |core| {
                answer(core.call(&name, &args).and_then(|result| Ok(result.ok_or_else(|| unknown(&name))?)));
            });
        }
        _ => {
            let app = app.clone();
            std::thread::spawn(move || answer(job(&app, &channel, &Args(args))));
        }
    }
    true
}

fn unknown(name: &str) -> String {
    format!("OpenDS5 does not know {name:?}.")
}

struct Args(Vec<Value>);

impl Args {
    fn get(&self, index: usize) -> &Value {
        self.0.get(index).unwrap_or(&Value::Null)
    }
    fn text(&self, index: usize) -> String {
        js::string(Some(self.get(index)))
    }
    fn on(&self, index: usize) -> bool {
        *self.get(index) == true
    }
    fn parse<T: DeserializeOwned>(&self, index: usize) -> Result<T> {
        Ok(T::deserialize(self.get(index))?)
    }
}

/// Calls of the bridge that wait for files, the network or a dialog.
const JOBS: [&str; 23] = [
    "listDevices", "listAudioHapticsSessions", "testHaptics", "testSpeaker", "listenToMic", "stopListeningToMic",
    "getGameArtwork", "searchGameArtwork", "applyGameArtwork", "applyInstalledGameArtwork", "removeGameArtwork",
    "listInstalledGames", "listCandidateGameProcesses", "pickGameExecutable",
    "exportTriggerProfile", "importTriggerProfiles",
    "getProfileLibraryCatalog", "installLibraryProfile", "resetLibraryProfile",
    "repairWindowsDeviceCache", "mountPicoBootloader", "flashPicoFirmware", "nukePicoFlash",
];

/// `{ ok: true, <key>: … }` or `{ ok: false, error }`.
fn outcome(key: &str, result: Result<Value>) -> Value {
    match result {
        Ok(value) => json!({ "ok": true, key: value }),
        Err(error) => json!({ "ok": false, "error": error.to_string() }),
    }
}

fn job(app: &Handle, channel: &str, args: &Args) -> Result<Value> {
    let shared = app.state::<App>();
    let shared = shared.inner();
    let snapshot = || shared.backend.ask(|core| core.bridge.snapshot());
    let key = || shared.backend.ask(|core| core.bridge.settings().steam_grid_db_api_key.clone());
    let done = Ok(Value::Null);
    match channel {
        "bridge:listDevices" => Ok(snapshot()?["diagnostics"]["rawDevices"].take()),
        "bridge:listAudioHapticsSessions" => {
            let connected = shared.backend.ask(|core| core.bridge.controller_connected())?;
            if connected { computer::audio_sessions() } else { Ok(json!([])) }
        }
        "bridge:testHaptics" => {
            if let Some((gain, persona)) = shared.backend.ask(|core| core.bridge.haptics_test())? {
                computer::test_haptics(gain, persona)?;
            }
            snapshot()
        }
        "bridge:testSpeaker" => {
            let (volume, persona) = shared.backend.ask(|core| {
                (core.bridge.settings().profile.speaker_volume_percent, core.bridge.persona())
            })?;
            computer::test_speaker(&shared.resources.join("test-speaker-tone.mp3"), volume, persona)?;
            snapshot()
        }

        "bridge:listenToMic" => {
            let time = Duration::from_millis(args.get(0).as_u64().unwrap_or(0)).min(MAX_LISTENING);
            // Another one, or a stop, ends this one.
            let turn = shared.listening.fetch_add(1, Ordering::Relaxed) + 1;
            let until = Instant::now() + time;
            computer::listen_to_mic(&|| {
                Instant::now() >= until || shared.listening.load(Ordering::Relaxed) != turn
            })?;
            done
        }
        "bridge:stopListeningToMic" => {
            shared.listening.fetch_add(1, Ordering::Relaxed);
            done
        }

        "bridge:getGameArtwork" => Ok(shared.artwork.data_urls().into()),
        "bridge:searchGameArtwork" => {
            Ok(outcome("results", artwork::search(&http::get, &key()?, &args.text(0)).map(|games| json!(games))))
        }
        "bridge:applyGameArtwork" => Ok(outcome("entry", find_artwork(shared, args, &key()?))),
        "bridge:applyInstalledGameArtwork" => Ok(outcome("entry", launcher_artwork(shared, args))),
        "bridge:removeGameArtwork" => {
            shared.artwork.remove(&args.text(0));
            Ok(shared.artwork.data_urls().into())
        }
        "bridge:listInstalledGames" => installed(shared, args.on(0)),
        "bridge:listCandidateGameProcesses" => {
            Ok(json!(app_core::processes::candidates(&app_core::processes::running(true), cfg!(windows))))
        }
        "bridge:pickGameExecutable" => {
            let dialog = file_dialog(app, "Choose the Game Executable");
            let dialog = if cfg!(windows) { dialog.add_filter("Programs", &["exe"]) } else { dialog };
            let Some(file) = dialog.blocking_pick_file() else { return done };
            let file = file.into_path()?;
            let name = file.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
            Ok(json!({ "processName": name, "title": installed_games::suggest_title(&file.to_string_lossy()) }))
        }

        "bridge:exportTriggerProfile" => {
            let id = args.text(0);
            let Some(profile) = shared.backend.ask(move |core| core.engine.store.get(&id))? else {
                return Ok(json!({ "saved": false }));
            };
            let dialog = file_dialog(app, "Export Trigger Profile").add_filter("Trigger Profiles", &["json"]);
            let Some(file) = dialog.set_file_name(export_name(&profile.name)).blocking_save_file() else {
                return Ok(json!({ "saved": false }));
            };
            let file = file.into_path()?;
            std::fs::write(&file, serde_json::to_string_pretty(&profile)? + "\n")?;
            Ok(json!({ "saved": true, "path": file }))
        }
        "bridge:importTriggerProfiles" => {
            let dialog = file_dialog(app, "Import Trigger Profiles").add_filter("Trigger Profiles", &["json"]);
            let files = dialog.blocking_pick_files().unwrap_or_default();
            let files = files.into_iter().map(|file| file.into_path()).collect::<std::result::Result<Vec<_>, _>>()?;
            shared.backend.ask(move |core| {
                let results: Vec<_> = files.iter().map(|file| {
                    let mut result = outcome("name", core.import(file).map(Value::from));
                    result["file"] = json!(file);
                    result
                }).collect();
                core.refresh_profiles();
                json!(results)
            })
        }
        "bridge:getProfileLibraryCatalog" => {
            let folder = shared.user_data.join("profile-library");
            std::fs::create_dir_all(&folder)?;
            Ok(json!(library::catalog(&folder, &http::get_text, now_ms())))
        }
        "bridge:installLibraryProfile" => {
            let file = args.get(0)["file"].as_str().unwrap_or_default().to_owned();
            Ok(outcome("profile", library::profile(&file, &http::get_text).and_then(|profile| {
                shared.backend.ask(move |core| {
                    let saved = core.engine.store.import(&profile, Source::Library, Some(&file), now_ms())?;
                    core.refresh_profiles();
                    Ok(json!(saved))
                })?
            })))
        }
        "bridge:resetLibraryProfile" => Ok(outcome("profile", reset_to_library(shared, args.text(0)))),
        // Only for the Pico dongle, or for Windows.
        "bridge:repairWindowsDeviceCache" | "bridge:mountPicoBootloader" | "bridge:flashPicoFirmware"
        | "bridge:nukePicoFlash" => {
            Err("This is not available here.".into())
        }

        "window:minimize" => with_main(app, |window| window.minimize()),
        "window:toggleMaximize" => with_main(app, |window| {
            if window.is_maximized()? { window.unmaximize() } else { window.maximize() }
        }),
        "window:isMaximized" => {
            Ok(app.get_webview_window(window::MAIN).is_some_and(|w| w.is_maximized().unwrap_or(false)).into())
        }
        "window:hide" => {
            window::hide_main(app);
            done
        }
        "window:openExternal" => {
            let url = args.text(0);
            let page = url.strip_suffix('/').unwrap_or(&url).to_ascii_lowercase();
            if PAGES.contains(&page.as_str()) {
                app::open(&url)?;
            }
            done
        }

        _ if channel.starts_with("vds:") => vds_job(app, shared, &channel[4..], args),
        _ if channel.starts_with("setup:") => setup_job(app, shared, &channel[6..]),
        _ if channel.starts_with("update:") => update_job(app, shared, &channel[7..], args),
        _ if channel.starts_with("app:") => app_job(app, shared, &channel[4..]),
        _ => Err(unknown(channel).into()),
    }
}

fn with_main(app: &Handle, act: impl FnOnce(&tauri::WebviewWindow) -> tauri::Result<()>) -> Result<Value> {
    if let Some(window) = app.get_webview_window(window::MAIN) {
        act(&window)?;
    }
    Ok(Value::Null)
}

fn file_dialog(app: &Handle, title: &str) -> FileDialogBuilder<tauri::Wry> {
    let dialog = app.dialog().file().set_title(title);
    match app.get_webview_window(window::MAIN) {
        Some(window) => dialog.set_parent(&window),
        None => dialog,
    }
}

// Games.

fn find_artwork(shared: &App, args: &Args, key: &str) -> Result<Value> {
    let id = args.text(0);
    let game: Option<Game> = args.parse(1)?;
    let profile = shared.backend.ask(move |core| core.engine.store.get(&id))?.ok_or("Unknown game profile")?;
    let entry = match game {
        Some(game) => Some(shared.artwork.apply(&http::get, key, &profile.id, &game)?),
        None => {
            let title = profile.meta.as_ref().and_then(|meta| meta.game.as_ref()).unwrap_or(&profile.name);
            shared.artwork.find(&http::get, key, &profile.id, title)?
        }
    };
    Ok(json!(entry.ok_or_else(|| format!("No cover art match for {}", profile.name))?))
}

/// The cover the launcher has for a game. Only one the scan found, so that
/// the interface cannot name any file.
fn launcher_artwork(shared: &App, args: &Args) -> Result<Value> {
    let (id, source_id) = (args.text(0), args.text(1));
    let known = shared.backend.ask({
        let id = id.clone();
        move |core| core.engine.store.get(&id).is_some()
    })?;
    let games = shared.installed_games.lock().unwrap().clone().unwrap_or_default();
    let game = games.into_iter().find(|game| known && game.source_id == source_id).ok_or("No artwork for this game")?;
    let entry = match &game.artwork {
        Some(Cover::File { path }) => shared.artwork.apply_file(&id, path, &game.name)?,
        Some(Cover::Url { url }) => shared.artwork.apply_url(&http::get, &id, url, &game.name)?,
        None => return Err("No artwork for this game".into()),
    };
    Ok(json!(entry))
}

fn installed(shared: &App, again: bool) -> Result<Value> {
    let games = {
        let mut games = shared.installed_games.lock().unwrap();
        if games.is_none() || again {
            *games = Some(installed_games::scan(&computer::game_folders(&shared.home)));
        }
        games.clone().unwrap_or_default()
    };
    let profiles = shared.backend.ask(|core| core.engine.store.list())?;
    let have: Vec<_> = profiles.into_iter().map(|profile| {
        plain_name(&profile.meta.and_then(|meta| meta.game).unwrap_or(profile.name))
    }).collect();
    let games = games.into_iter().filter(|game| !have.contains(&plain_name(&game.name))).map(|game| {
        let cover = match &game.artwork {
            Some(Cover::File { path }) => artwork::data_url(path),
            Some(Cover::Url { url }) => Some(url.clone()),
            None => None,
        };
        let junk: Vec<_> = game.process_candidates.iter().filter(|name| installed_games::is_likely_junk(name)).collect();
        let mut entry = json!(game);
        entry["junkCandidates"] = json!(junk);
        entry["cover"] = json!(cover);
        entry
    }).collect::<Vec<_>>();
    Ok(json!({ "games": games, "errors": [] }))
}

fn reset_to_library(shared: &App, id: String) -> Result<Value> {
    let current = shared.backend.ask({
        let id = id.clone();
        move |core| core.engine.store.get(&id)
    })?;
    let file = current.and_then(|profile| profile.meta).and_then(|meta| meta.library_file)
        .ok_or("This profile did not come from the library.")?;
    let profile = library::profile(&file, &http::get_text)?;
    shared.backend.ask(move |core| {
        let restored = core.engine.store.reset_to_library(&id, &profile, now_ms())?;
        core.refresh_profiles();
        Ok(json!(restored))
    })?
}

// vdsd and pairing.

struct PairingSteps<'a> {
    app: &'a Handle,
    shared: &'a App,
}

impl Steps for PairingSteps<'_> {
    fn status(&mut self) -> Status {
        self.shared.vds.status()
    }
    fn set_mode(&mut self, mode: BluetoothMode) -> Result<Status> {
        self.shared.vds.set_bluetooth_mode(mode)
    }
    fn adapter_ready(&mut self) -> Option<bool> {
        computer::adapter_ready()
    }
    fn pair(&mut self) -> Outcome {
        let cancelled = || self.shared.pairing_cancelled.load(Ordering::Relaxed);
        if cancelled() {
            return Outcome::Cancelled;
        }
        computer::pair(&cancelled, &mut |stage| self.shared.emit(self.app, "vds:pairProgress", stage))
    }
    fn attach(&mut self, address: &str) -> Result<Status> {
        self.shared.vds.attach(address)
    }
    fn progress(&mut self, stage: Stage) {
        self.shared.emit(self.app, "vds:pairProgress", stage);
    }
    fn sleep(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}

fn vds_job(app: &Handle, shared: &App, name: &str, args: &Args) -> Result<Value> {
    let vds = &shared.vds;
    Ok(match name {
        "getStatus" => json!(vds.status()),
        "getVersion" => json!(vds.version()),
        "attach" => json!(vds.attach(&args.text(0))?),
        "detach" => json!(vds.detach(&args.text(0))?),
        "setBluetoothMode" => json!(vds.set_bluetooth_mode(args.parse(0)?)?),
        "setBluetoothAuto" => json!(vds.set_bluetooth_auto(args.on(0), args.parse(1)?)?),
        "getDaemonLog" => {
            let lines = args.get(0).as_u64().filter(|lines| *lines > 0).unwrap_or(200);
            json!(vds.daemon_log(lines as usize))
        }
        "getAudioStats" => json!(vds.audio_stats()),
        "setDaemonTrace" => json!(vds.set_trace(args.parse::<TraceScope>(0)?, args.on(1))),
        "pairStart" => {
            shared.pairing_cancelled.store(false, Ordering::Relaxed);
            let (result, status) = pair_new(&mut PairingSteps { app, shared })?;
            json!({ "result": result, "status": status })
        }
        "pairCancel" => {
            shared.pairing_cancelled.store(true, Ordering::Relaxed);
            Value::Null
        }
        "forget" => {
            let address = args.text(0);
            let registered = vds.status().controllers.iter()
                .any(|controller| controller.registered && controller.address.eq_ignore_ascii_case(&address));
            if registered {
                vds.detach(&address)?;
            }
            let error = computer::forget(&address).err().unwrap_or_default();
            json!({ "status": vds.status(), "error": error })
        }
        "steamInputActive" => json!(computer::steam_input_active(&shared.home)),
        "getLargerAudioBlocks" => {
            json!(app_core::audio_blocks::path(&computer::config_home(&shared.home)).exists())
        }
        "setLargerAudioBlocks" => {
            use app_core::audio_blocks::{path, restart_pipewire, set};
            json!(set(&path(&computer::config_home(&shared.home)), args.on(0), restart_pipewire)?)
        }
        "uninstallSystem" => {
            if shared.packaged || shared.uninstalling.swap(true, Ordering::Relaxed) {
                return Ok(json!(1));
            }
            let purge = args.on(0);
            let exit = shared.installer.uninstall(purge, &mut |event| shared.emit(app, "vds:uninstallProgress", event));
            shared.uninstalling.store(false, Ordering::Relaxed);
            // The next launch offers to install again.
            if !purge {
                shared.backend.save(json!({ "setupSkipped": false }));
            }
            json!(exit)
        }
        "quitApp" => {
            app::quit(app);
            Value::Null
        }
        _ => return Err(unknown(name).into()),
    })
}

fn setup_job(app: &Handle, shared: &App, name: &str) -> Result<Value> {
    let close = |skipped: bool| {
        shared.backend.save(json!({ "setupSkipped": skipped }));
        if let Some(window) = app.get_webview_window(window::SETUP) {
            window.close()?;
        }
        Ok(Value::Null)
    };
    let log = shared.setup_log.lock().unwrap().clone();
    match name {
        "get-plan" => Ok(match shared.installer.plan() {
            Ok(steps) => json!({ "steps": steps }),
            Err(error) => json!({ "unsupported": error.to_string() }),
        }),
        "install" => {
            shared.installer.install(false, &mut |event| {
                if let Some(log) = event["log"].as_str() {
                    *shared.setup_log.lock().unwrap() = Some(PathBuf::from(log));
                }
                window::emit(app, window::SETUP, "setup:progress", event);
            });
            Ok(Value::Null)
        }
        "skip" => close(true),
        // The app picks vdsd or the Pico when it starts.
        "finish" if cfg!(windows) => {
            shared.backend.save(json!({ "setupSkipped": false }));
            app::restart(app)?;
            Ok(Value::Null)
        }
        "finish" => close(false),
        "open-log" => {
            if let Some(log) = log {
                app::open(&log.to_string_lossy())?;
            }
            Ok(Value::Null)
        }
        "copy-diagnostics" => {
            let log = log.and_then(|log| std::fs::read(log).ok()).unwrap_or_default();
            let log = String::from_utf8_lossy(&log);
            let lines: Vec<_> = log.lines().collect();
            let tail = lines[lines.len().saturating_sub(LOG_TAIL)..].join("\n");
            app.clipboard().write_text(format!("OpenDS5 install diagnostics\n{tail}"))?;
            Ok(Value::Null)
        }
        _ => Err(unknown(name).into()),
    }
}

fn update_job(app: &Handle, shared: &App, name: &str, args: &Args) -> Result<Value> {
    let updater = &shared.updater;
    let update_driver = |recorded: &str| {
        let bundled = setup::driver_hash(&shared.resources.join("vds-bin"));
        let installed = setup::driver_version();
        let hash = updater.update_driver(recorded, bundled, installed.as_deref(), |event| shared.installer.install(true, event));
        // Without one it failed, and the next launch tries again.
        if let Some(hash) = hash {
            shared.backend.save(json!({ "installedModuleSourceHash": hash }));
        }
    };
    match name {
        "check" => {
            updater.clean_up();
            let settings = shared.backend.ask(|core| core.bridge.settings().clone())?;
            // This may be the first start of a new version.
            if updater.state() == State::Idle {
                update_driver(&settings.installed_module_source_hash);
            }
            if updater.state() == State::Idle && settings.auto_update_check_enabled {
                shared.check_for_update(app, &settings.skipped_update_versions);
            }
            Ok(json!(updater.state()))
        }
        "check-now" => {
            let mut failed = false;
            if updater.state() == State::Idle {
                shared.backend.save(json!({ "lastUpdateCheckAt": now_ms() }));
                failed = updater.check(&[]).is_err();
            }
            Ok(json!({ "state": updater.state(), "failed": failed }))
        }
        "start" => {
            updater.start();
            Ok(Value::Null)
        }
        "rebuild" => {
            update_driver("");
            Ok(Value::Null)
        }
        "skip" => {
            let version = args.text(0);
            shared.backend.send(move |core| {
                let mut skipped = core.bridge.settings().skipped_update_versions.clone();
                if !skipped.contains(&version) {
                    skipped.push(version);
                    if let Err(error) = core.bridge.save(json!({ "skippedUpdateVersions": skipped })) {
                        log::warn!("Saving the settings failed: {error}");
                    }
                }
            });
            Ok(Value::Null)
        }
        "dismiss" => Ok(Value::Null),
        "restart" => {
            if let Some(installer) = updater.installer() {
                // Replaces this version without questions and starts the new one.
                std::process::Command::new(installer).args(["/S", "/UPDATE", "/R"]).spawn()?;
                app::quit(app);
            } else {
                app::restart(app)?;
            }
            Ok(Value::Null)
        }
        "open-release-page" => {
            app::open(RELEASES_PAGE)?;
            Ok(Value::Null)
        }
        _ => Err(unknown(name).into()),
    }
}

fn app_job(app: &Handle, shared: &App, name: &str) -> Result<Value> {
    match name {
        "version" => Ok(env!("CARGO_PKG_VERSION").into()),
        "settings-path" => Ok(json!(shared.user_data.join("settings.json"))),
        "copy-support-report" => {
            let snapshot = shared.backend.ask(|core| core.bridge.snapshot())?;
            let (vdsd_version, vds, daemon_log) = if shared.vdsd {
                (shared.vds.version(), Some(shared.vds.status()), Some(shared.vds.daemon_log(200)))
            } else {
                (None, None, None)
            };
            let report = Report {
                app_version: env!("CARGO_PKG_VERSION"),
                webview: (if cfg!(windows) { "WebView2" } else { "WebKitGTK" }, &tauri::webview_version()?),
                platform: if cfg!(windows) { "win32" } else { "linux" },
                arch: std::env::consts::ARCH,
                os_name: &computer::os_name(),
                kernel: &computer::kernel(),
                install_type: match shared.updater.install() {
                    app_core::update::Install::AppImage(_) => "AppImage",
                    app_core::update::Install::Package => "distro package",
                    app_core::update::Install::NixOs => "NixOS",
                    app_core::update::Install::Windows(_) => "Windows installer",
                    app_core::update::Install::Other => "development build",
                },
                vdsd_version: vdsd_version.as_deref(),
                driver: setup::driver_version().as_deref(),
                snapshot: &snapshot,
                vds: vds.as_ref(),
                daemon_log: daemon_log.as_ref(),
                home: &shared.home.to_string_lossy(),
                now: now_ms(),
            }.text();
            app.clipboard().write_text(report)?;
            Ok(Value::Null)
        }
        "backup-settings" => {
            let name = format!("OpenDS5-settings-{}.json", &iso(now_ms())[..10]);
            let dialog = file_dialog(app, "Back up OpenDS5 settings").add_filter("OpenDS5 settings backup", &["json"]);
            let Some(file) = dialog.set_file_name(name).blocking_save_file() else { return Ok("cancelled".into()) };
            std::fs::write(file.into_path()?, backup::create(&shared.user_data, env!("CARGO_PKG_VERSION"), now_ms())?)?;
            Ok("saved".into())
        }
        "restore-settings" => {
            let dialog = file_dialog(app, "Restore OpenDS5 settings").add_filter("OpenDS5 settings backup", &["json"]);
            let Some(file) = dialog.blocking_pick_file() else { return Ok("cancelled".into()) };
            let text = std::fs::read_to_string(file.into_path()?)?;
            let backup = backup::parse(&text)?;
            let made: Value = serde_json::from_str(&text)?;
            let made = made["createdAt"].as_str().and_then(|made| made.get(..10));
            let made = made.map(|day| format!(" from {day}")).unwrap_or_default();
            let mut question = app.dialog().message(format!(
                "Restore the settings backup{made}?\n\nYour current settings, trigger profiles and game artwork are \
                 replaced. OpenDS5 restarts to finish.",
            )).title("OpenDS5").buttons(MessageDialogButtons::OkCancelCustom("Restore and Restart".into(), "Cancel".into()));
            if let Some(window) = app.get_webview_window(window::MAIN) {
                question = question.parent(&window);
            }
            if !question.blocking_show() {
                return Ok("cancelled".into());
            }
            backup::stage(&shared.user_data, &backup)?;
            app::restart(app)?;
            Ok("restarting".into())
        }
        _ => Err(unknown(name).into()),
    }
}

