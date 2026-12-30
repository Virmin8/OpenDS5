// SPDX-License-Identifier: AGPL-3.0-only
//! What the parts of the app share, and how it starts and ends.

use crate::core::{Backend, Core, Event, Places};
use crate::tray::{Shown, Tray};
use crate::{START_IN_TRAY, computer, notify, window};
use app_core::Result;
use app_core::artwork::Artwork;
use app_core::installed_games::InstalledGame;
use app_core::setup::Installer;
use app_core::time::now_ms;
use app_core::update::{Install, Internet, PACMAN_DATABASE, PackageWatch, State, Updater, is_check_due};
use app_core::vds::Vds;
use app_core::window_state::Rect;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tauri::Manager;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

pub type Handle = tauri::AppHandle;

const HOUR: Duration = Duration::from_secs(60 * 60);
const PACKAGE_CHECK: Duration = Duration::from_secs(20);
/// Tells a restarted app to wait for its predecessor: it holds the other end
/// of the new one's input until it is gone.
pub const WAITS: &str = "OPENDS5_WAITS_FOR_PREDECESSOR";

pub struct App {
    pub user_data: PathBuf,
    pub home: PathBuf,
    pub resources: PathBuf,
    /// Starts the installed app; none for a development build.
    pub launcher: Option<PathBuf>,
    /// A package manager owns the app, vdsd and the driver.
    pub packaged: bool,
    pub vdsd: bool,
    pub backend: Backend,
    pub vds: Vds,
    pub artwork: Arc<Artwork>,
    pub installer: Installer,
    pub updater: Updater,
    /// Scanned once, unless the user asks again.
    pub installed_games: Mutex<Option<Vec<InstalledGame>>>,
    pub pairing_cancelled: AtomicBool,
    /// Counts the times listening to the microphone began or was stopped.
    pub listening: AtomicU64,
    pub uninstalling: AtomicBool,
    pub setup_log: Mutex<Option<PathBuf>>,

    pub normal_bounds: Mutex<Option<Rect>>,
    pub maximized: AtomicBool,
    pub maximize_when_shown: AtomicBool,
    pub loaded: AtomicBool,
    pub window_changes: AtomicU64,
    /// Whether the window is visible, and the snapshot it missed if not.
    seen: Mutex<(bool, Option<Value>)>,
    scale: AtomicU64,
    start_with_system: AtomicBool,
    tray: Mutex<Option<(Tray, Shown)>>,
    started: AtomicBool,
    quitting: AtomicBool,
    announced: Mutex<HashSet<String>>,
    used_electron: bool,
}

fn how_installed(launcher: Option<&Path>, packaged: bool, user_data: &Path) -> Install {
    if cfg!(windows) {
        return Install::Windows(user_data.join("updates"));
    }
    if packaged {
        return Install::Package;
    }
    if app_core::update::is_nixos(&std::fs::read_to_string("/etc/os-release").unwrap_or_default()) {
        return Install::NixOs;
    }
    launcher.map_or(Install::Other, |app| Install::AppImage(app.into()))
}

/// The AppImage this runs from.
fn app_image() -> Option<PathBuf> {
    app_core::command::app_dir()?;
    std::env::var_os("APPIMAGE").map(PathBuf::from)
}

/// What starts the app when a package manager installed it.
fn package_launcher() -> Option<PathBuf> {
    let given = std::env::var_os("OPENDS5_LAUNCHER").filter(|path| !path.is_empty()).map(PathBuf::from);
    given.or_else(|| std::env::current_exe().ok().filter(|exe| exe == Path::new("/usr/bin/opends5")))
}

pub fn user_data(config_home: &Path) -> PathBuf {
    std::env::var_os("OPENDS5_USER_DATA").map_or_else(|| config_home.join("OpenDS5"), PathBuf::from)
}

/// Where the installer and other files beside the app are.
pub fn resources(app_folder: PathBuf) -> PathBuf {
    let development = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources"));
    if cfg!(debug_assertions) && development.exists() { development.into() } else { app_folder }
}

pub fn installer(resources: &Path) -> Installer {
    let script = if cfg!(windows) { "installer/windows/opends5-setup.ps1" } else { "installer/opends5-install" };
    Installer { script: resources.join(script), version: env!("CARGO_PKG_VERSION").into() }
}

impl App {
    fn open(app: &Handle) -> Result<Self> {
        let home = app.path().home_dir()?;
        let user_data = user_data(&computer::config_home(&home));
        let used_electron = user_data.join("Local Storage").exists() && !user_data.join("webview").exists();
        app_core::backup::migrate_legacy(&user_data, now_ms())
            .unwrap_or_else(|error| log::warn!("Taking over the older settings failed: {error}"));
        match app_core::backup::apply_staged(&user_data) {
            Ok(true) => log::info!("Restored the settings from a backup."),
            Ok(false) => {}
            Err(error) => log::error!("Restoring the settings failed: {error}"),
        }

        let packaged_launcher = package_launcher();
        let packaged = cfg!(target_os = "linux") && packaged_launcher.is_some();
        let launcher = if cfg!(windows) { std::env::current_exe().ok() } else { app_image().or(packaged_launcher) };
        let resources = resources(app.path().resource_dir()?);
        let vdsd = computer::uses_vdsd();
        let artwork = Arc::new(Artwork::open(user_data.join("game-artwork"))?);
        let vds = Vds::default();
        let places = Places { user_data: user_data.clone(), socket: vds.socket().into(), vdsd };
        let handle = app.clone();
        let backend = Backend::start(&places, artwork.clone(), move |event| {
            // Until the app is ready, the interface asks by itself.
            if let Some(shared) = handle.try_state::<Self>() {
                shared.on_news(&handle, event);
            }
        })?;
        // The system knows best whether it starts the app.
        let config_home = computer::config_home(&home);
        if let Some(starts) = computer::starts_with_system(&config_home) {
            backend.send(move |core| {
                if core.bridge.settings().launch_at_startup_enabled != starts
                    && let Err(error) = core.bridge.save(json!({ "launchAtStartupEnabled": starts }))
                {
                    log::warn!("Saving the settings failed: {error}");
                }
            });
        }
        let settings = backend.ask(|core| core.bridge.settings().clone())?;
        let handle = app.clone();
        let install = how_installed(launcher.as_deref(), packaged, &user_data);
        let updater = Updater::new(env!("CARGO_PKG_VERSION"), install, Box::new(Internet), Box::new(move |state| {
            window::emit(&handle, window::MAIN, "update:state", state.clone());
        }));
        Ok(Self {
            installer: installer(&resources),
            user_data, home, resources, launcher, packaged, vdsd, backend, vds, artwork, updater, used_electron,
            installed_games: Mutex::default(),
            pairing_cancelled: AtomicBool::default(),
            listening: AtomicU64::default(),
            uninstalling: AtomicBool::default(),
            setup_log: Mutex::default(),
            normal_bounds: Mutex::default(),
            maximized: AtomicBool::default(),
            maximize_when_shown: AtomicBool::default(),
            loaded: AtomicBool::default(),
            window_changes: AtomicU64::default(),
            seen: Mutex::default(),
            scale: AtomicU64::new(f64::from(settings.ui_scale_percent).to_bits()),
            start_with_system: AtomicBool::new(settings.launch_at_startup_enabled),
            tray: Mutex::default(),
            started: AtomicBool::default(),
            quitting: AtomicBool::default(),
            announced: Mutex::default(),
        })
    }

    /// What the page needs to know before it asks.
    pub fn page_script(&self) -> String {
        let facts = json!({
            "platform": if cfg!(windows) { "win32" } else { "linux" },
            "vdsd": self.vdsd,
            "systemPackage": self.packaged,
        });
        // Whoever used the older app has seen its introduction.
        let seen = if self.used_electron {
            "try { localStorage.setItem('ds5bridge.startupTutorialCompleted.v1', '1'); } catch {}"
        } else {
            ""
        };
        format!("window.OPENDS5 = {facts}; {seen}")
    }

    pub fn scale(&self) -> f64 {
        f64::from_bits(self.scale.load(Ordering::Relaxed))
    }

    pub fn emit(&self, app: &Handle, event: &str, payload: impl serde::Serialize + Clone) {
        window::emit(app, window::MAIN, event, payload);
    }

    pub fn set_visible(&self, app: &Handle, visible: bool) {
        let missed = {
            let mut seen = self.seen.lock().unwrap();
            seen.0 = visible;
            seen.1.take_if(|_| visible)
        };
        if let Some(snapshot) = missed {
            self.emit(app, "bridge:snapshot", snapshot);
        }
    }

    fn on_news(&self, app: &Handle, event: Event) {
        match event {
            Event::Snapshot(snapshot) => {
                self.follow_settings(app, &snapshot["settings"]);
                self.show_in_tray(&snapshot);
                let mut seen = self.seen.lock().unwrap();
                if seen.0 {
                    drop(seen);
                    self.emit(app, "bridge:snapshot", snapshot);
                } else {
                    seen.1 = Some(snapshot);
                }
            }
            Event::Engine(status) => self.emit(app, "bridge:triggerProfileEngineStatus", status),
            Event::Games(status) => self.emit(app, "bridge:gameSettingsStatus", status),
            Event::Stick(sample) if self.seen.lock().unwrap().0 => self.emit(app, "bridge:stickSample", sample),
            Event::Stick(_) => {}
            Event::Toast(text) => notify::show(app, "OpenDS5", &text, false),
        }
    }

    fn follow_settings(&self, app: &Handle, settings: &Value) {
        let scale = settings["uiScalePercent"].as_f64().unwrap_or(100.0);
        if self.scale.swap(scale.to_bits(), Ordering::Relaxed) != scale.to_bits() {
            let app = app.clone();
            thread::spawn(move || window::apply_scale(&app, scale));
        }
        let starts = settings["launchAtStartupEnabled"] == true;
        if self.start_with_system.swap(starts, Ordering::Relaxed) != starts {
            let config_home = computer::config_home(&self.home);
            if let Err(error) = computer::set_start_with_system(&config_home, self.launcher.as_deref(), starts) {
                log::warn!("Changing whether OpenDS5 starts with the system failed: {error}");
            }
        }
    }

    fn show_in_tray(&self, snapshot: &Value) {
        if let Some((tray, shown)) = self.tray.lock().unwrap().as_mut() {
            let now = Shown::new(snapshot, self.vdsd);
            if *shown != now {
                shown.clone_from(&now);
                tray.show(now);
            }
        }
    }

    /// The setup is done, was skipped, or was closed to be asked again.
    pub fn setup_closed(&self, app: &Handle) {
        if let Err(error) = self.start(app) {
            log::error!("Starting failed: {error}");
            app.exit(1);
        }
    }

    /// Opens the window and lets the bridge look for controllers.
    fn start(&self, app: &Handle) -> Result<()> {
        if self.started.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        let in_tray = std::env::args().any(|arg| arg == START_IN_TRAY);
        let (minimized, snapshot) = self.backend.ask(|core: &mut Core| {
            core.running = true;
            (core.bridge.settings().start_minimized_enabled, core.bridge.snapshot())
        })?;
        window::open_main(app, !in_tray && !minimized)?;
        let shown = Shown::new(&snapshot, self.vdsd);
        match Tray::new(app, shown.clone()) {
            Ok(tray) => *self.tray.lock().unwrap() = Some((tray, shown)),
            Err(error) => {
                log::warn!("There is no system tray: {error}");
            }
        }
        self.watch_updates(app);
        Ok(())
    }

    fn watch_updates(&self, app: &Handle) {
        let handle = app.clone();
        thread::spawn(move || loop {
            thread::sleep(HOUR);
            let shared = handle.state::<Self>();
            let Ok(settings) = shared.backend.ask(|core| core.bridge.settings().clone()) else { return };
            let due = is_check_due(settings.last_update_check_at.as_u64().unwrap_or(0), now_ms());
            if settings.auto_update_check_enabled && due && shared.updater.state() == State::Idle {
                shared.check_for_update(&handle, &settings.skipped_update_versions);
            }
        });
        if self.packaged {
            let handle = app.clone();
            thread::spawn(move || {
                let mut watch = PackageWatch::new(PACMAN_DATABASE.into(), env!("CARGO_PKG_VERSION"));
                loop {
                    if let Some(version) = watch.check() {
                        handle.state::<Self>().updater.package_upgraded(&version);
                        let title = format!("OpenDS5 {version} is installed");
                        notify::show(&handle, &title, "Restart OpenDS5 to start using it.", true);
                    }
                    thread::sleep(PACKAGE_CHECK);
                }
            });
        }
    }

    /// Announces a new version once.
    pub fn check_for_update(&self, app: &Handle, skipped: &[String]) {
        self.backend.save(json!({ "lastUpdateCheckAt": now_ms() }));
        match self.updater.check(skipped) {
            Ok(state) => {
                if let Some((version, advice)) = state.announcement()
                    && self.announced.lock().unwrap().insert(version.into())
                {
                    notify::show(app, &format!("OpenDS5 {version} is available"), advice, true);
                }
            }
            Err(error) => log::info!("Looking for a new version failed: {error}"),
        }
    }
}

/// Called once Tauri is ready and no other instance runs.
pub fn start(app: &Handle) -> Result<()> {
    let home = app.path().home_dir()?;
    if computer::older_app_running(&user_data(&computer::config_home(&home))) {
        // Both would steer the controller and write the same settings.
        let handle = app.clone();
        app.dialog().message("Another version of OpenDS5 is still running. Quit it from its tray icon, then start this one again.")
            .title("OpenDS5").kind(MessageDialogKind::Warning).show(move |_| handle.exit(0));
        return Ok(());
    }
    app.manage(App::open(app)?);
    let shared = app.state::<App>();
    let skipped = shared.backend.ask(|core| core.bridge.settings().setup_skipped)?;
    // For working on the wizard, which only shows without a driver.
    let forced = std::env::var_os("OPENDS5_SHOW_SETUP").is_some();
    if forced || !shared.packaged && !skipped && computer::setup_needed(&shared.resources) {
        return window::open_setup(app);
    }
    shared.start(app)
}

/// Releases the controller, then ends.
pub fn quit(app: &Handle) {
    let app = app.clone();
    thread::spawn(move || {
        if let Some(shared) = app.try_state::<App>()
            && !shared.quitting.swap(true, Ordering::Relaxed)
        {
            shared.backend.stop();
        }
        app.exit(0);
    });
}

/// Starts the app again, from its new files after an update.
pub fn restart(app: &Handle) -> Result<()> {
    let launcher = app.state::<App>().launcher.clone();
    let program = launcher.map_or_else(std::env::current_exe, Ok)?;
    let mut child = app_core::command::program(program).env(WAITS, "1").stdin(Stdio::piped()).spawn()?;
    // Closes with this process, which is what the new one waits for.
    std::mem::forget(child.stdin.take());
    quit(app);
    Ok(())
}

/// Opens a web page or file with the desktop's program for it.
#[cfg(target_os = "linux")]
pub fn open(target: &str) -> Result<()> {
    let mut error = None;
    for mut command in open::commands(target) {
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        match app_core::command::clean(&mut command).spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || child.wait());
                return Ok(());
            }
            Err(failed) => error = Some(failed),
        }
    }
    Err(error.map_or("nothing can open it".into(), Into::into))
}

#[cfg(windows)]
pub fn open(target: &str) -> Result<()> {
    Ok(open::that_detached(target)?)
}
