// SPDX-License-Identifier: AGPL-3.0-only

use super::Worker;
use crate::core::Places;
use app_core::bridge::{AudioHaptics, AudioHapticsEvent, HidDevice, Host, Transport};
use app_core::installed_games::Roots;
use app_core::pairing::{Outcome, Stage};
use app_core::protocol::HostPersonaMode;
use app_core::vds::VdsTransport;
use app_core::windows::pico::Pico;
use app_core::windows::player::{self, HapticsPlayer};
use app_core::windows::{devices, endpoints, keyboard, pairing, programs, sessions};
use app_core::{Result, setup};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SERVICE: &str = "vdsd";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "OpenDS5";
/// How the Electron app called itself there.
const OLDER_RUN_NAME: &str = "io.github.sundaymoments.ds5bridge";

pub struct Computer {
    /// Without one, a Pico is the bridge.
    socket: Option<String>,
    audio_haptics: Option<HapticsPlayer>,
    event: Arc<dyn Fn(AudioHapticsEvent) + Send + Sync>,
    keys: Worker,
}

impl Computer {
    pub fn new(places: &Places, event: impl Fn(AudioHapticsEvent) + Send + Sync + 'static) -> Self {
        Self {
            socket: places.vdsd.then(|| places.socket.clone()),
            audio_haptics: None,
            event: Arc::new(event),
            keys: Worker::new(),
        }
    }
}

impl Host for Computer {
    fn now(&self) -> u64 {
        app_core::time::now_ms()
    }

    fn open(&mut self) -> Result<Box<dyn Transport>> {
        Ok(match &self.socket {
            Some(socket) => Box::new(VdsTransport::open(socket)?),
            None => Box::new(Pico::open()?),
        })
    }

    fn hid_devices(&mut self) -> Vec<HidDevice> {
        devices::hid_devices()
    }

    fn press_keys(&mut self, codes: Vec<u8>) {
        self.keys.run(move || {
            if let Err(error) = keyboard::press(&codes) {
                log::warn!("Pressing keys failed: {error}");
            }
        });
    }

    /// With the microphone off, vdsd keeps it closed, so it is silent anyway.
    fn set_mic_muted(&mut self, _: bool) {}

    fn set_audio_haptics(&mut self, haptics: Option<AudioHaptics>) {
        let Some(haptics) = haptics else {
            self.audio_haptics = None;
            return;
        };
        if let Some(player) = self.audio_haptics.as_ref().filter(|player| player.suits(&haptics)) {
            player.configure(&haptics);
            return;
        }
        // The old one stops first.
        self.audio_haptics = None;
        let event = self.event.clone();
        match HapticsPlayer::start(&haptics, move |news| event(news)) {
            Ok(player) => self.audio_haptics = Some(player),
            Err(error) => (self.event)(AudioHapticsEvent::Stopped(error.to_string())),
        }
    }

    fn output_is_bridge(&mut self) -> bool {
        endpoints::output_is_bridge()
    }

    fn set_output_to_bridge(&mut self, persona: HostPersonaMode) -> Result<()> {
        endpoints::set_output_to_bridge(persona)
    }
}

pub fn audio_sessions() -> Result<Value> {
    Ok(json!(sessions::sessions()?))
}

pub fn test_haptics(gain_percent: u16, persona: HostPersonaMode) -> Result<()> {
    player::play_haptics_test(gain_percent, persona)
}

pub fn test_speaker(sound: &Path, volume_percent: u16, persona: HostPersonaMode) -> Result<()> {
    player::play_speaker_test(sound, volume_percent, persona)
}

pub fn listen_to_mic(stopped: &dyn Fn() -> bool) -> Result<()> {
    player::listen_to_mic(stopped)
}

pub fn pair(cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(Stage)) -> Outcome {
    pairing::pair(cancelled, progress)
}

/// Pairing itself tells when there is no Bluetooth.
pub fn adapter_ready() -> Option<bool> {
    Some(true)
}

pub fn forget(address: &str) -> std::result::Result<(), String> {
    pairing::forget(address)
}

fn folder(variable: &str, usual: PathBuf) -> PathBuf {
    std::env::var_os(variable).filter(|folder| !folder.is_empty()).map_or(usual, PathBuf::from)
}

pub fn game_folders(home: &Path) -> Roots {
    Roots::windows(
        home,
        &config_home(home),
        &folder("ProgramData", r"C:\ProgramData".into()),
        &folder("ProgramFiles(x86)", r"C:\Program Files (x86)".into()),
        programs::registry_text(r"Software\Valve\Steam", "SteamPath").map(PathBuf::from),
    )
}

/// Only known for Linux.
pub fn steam_input_active(_home: &Path) -> bool {
    false
}

pub fn prepare_interface() {
    programs::set_app_id(crate::APP_ID);
}

pub fn config_home(home: &Path) -> PathBuf {
    folder("APPDATA", home.join(r"AppData\Roaming"))
}

pub fn uses_vdsd() -> bool {
    match std::env::var("OPENDS5_VDSD").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => programs::service_exists(SERVICE),
    }
}

pub fn os_name() -> String {
    programs::system().0
}

pub fn kernel() -> String {
    programs::system().1
}

/// Whether this system still needs vdsd, or this app's version of it.
pub fn setup_needed(resources: &Path) -> bool {
    let installed = folder("ProgramW6432", r"C:\Program Files".into()).join(r"OpenDS5\vds\vdsd.exe");
    let bundled = resources.join("vds-win").join("vdsd.exe");
    setup::is_windows_setup_needed(&bundled, &installed, || programs::service_exists(SERVICE))
}

pub fn starts_with_system(_config_home: &Path) -> Option<bool> {
    Some([RUN_NAME, OLDER_RUN_NAME].iter().any(|name| programs::registry_text(RUN_KEY, name).is_some()))
}

pub fn set_start_with_system(_config_home: &Path, launcher: Option<&Path>, enabled: bool) -> Result<()> {
    programs::set_registry_text(RUN_KEY, OLDER_RUN_NAME, None)?;
    let command = launcher.filter(|_| enabled)
        .map(|launcher| format!("\"{}\" {}", launcher.display(), crate::START_IN_TRAY));
    programs::set_registry_text(RUN_KEY, RUN_NAME, command.as_deref())
}

/// The older app in Electron, if it runs with the same settings.
pub fn older_app_running(user_data: &Path) -> bool {
    // Chromium's lock, which goes away with the program.
    user_data.join("lockfile").exists()
}
