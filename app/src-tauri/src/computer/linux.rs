// SPDX-License-Identifier: AGPL-3.0-only

use super::Worker;
use crate::core::Places;
use app_core::bridge::{AudioHaptics, AudioHapticsEvent, HidDevice, Host, Transport};
use app_core::installed_games::Roots;
use app_core::linux_audio::{self, HapticsPlayer};
use app_core::pairing::{self, Outcome, Stage};
use app_core::protocol::HostPersonaMode;
use app_core::vds::VdsTransport;
use app_core::{Result, command, keys};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const KEYS_TIMEOUT: Duration = Duration::from_secs(3);

pub struct Computer {
    socket: String,
    audio_haptics: Option<HapticsPlayer>,
    event: Arc<dyn Fn(AudioHapticsEvent) + Send + Sync>,
    sound: Worker,
    keys: Worker,
}

impl Computer {
    pub fn new(places: &Places, event: impl Fn(AudioHapticsEvent) + Send + Sync + 'static) -> Self {
        Self {
            socket: places.socket.clone(),
            audio_haptics: None,
            event: Arc::new(event),
            sound: Worker::new(),
            keys: Worker::new(),
        }
    }
}

fn press(codes: &[u8]) -> Result<()> {
    let words = keys::linux_command(codes)?;
    let (program, args) = words.split_first().ok_or("no keys")?;
    command::text(command::program(program).args(args), KEYS_TIMEOUT).map(drop)
}

impl Host for Computer {
    fn now(&self) -> u64 {
        app_core::time::now_ms()
    }

    fn open(&mut self) -> Result<Box<dyn Transport>> {
        Ok(Box::new(VdsTransport::open(&self.socket)?))
    }

    fn hid_devices(&mut self) -> Vec<HidDevice> {
        hid_devices(Path::new("/sys/class/hidraw"))
    }

    fn press_keys(&mut self, codes: Vec<u8>) {
        self.keys.run(move || {
            if let Err(error) = press(&codes) {
                log::warn!("Pressing keys failed: {error}");
            }
        });
    }

    fn set_mic_muted(&mut self, muted: bool) {
        self.sound.run(move || {
            if let Err(error) = linux_audio::set_mic_muted(muted) {
                log::warn!("Switching the controller's microphone failed: {error}");
            }
        });
    }

    fn set_audio_haptics(&mut self, haptics: Option<AudioHaptics>) {
        match (haptics, &self.audio_haptics) {
            (None, _) => self.audio_haptics = None,
            (Some(haptics), Some(player)) => player.configure(&haptics),
            (Some(haptics), None) => {
                let event = self.event.clone();
                self.audio_haptics = Some(HapticsPlayer::start(&haptics, move |news| event(news)));
            }
        }
    }

    fn output_is_bridge(&mut self) -> bool {
        linux_audio::output_is_bridge()
    }

    fn set_output_to_bridge(&mut self, _: HostPersonaMode) -> Result<()> {
        linux_audio::set_output_to_bridge()
    }
}

/// The controllers and other input devices, for the diagnostics.
fn hid_devices(folder: &Path) -> Vec<HidDevice> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut devices: Vec<_> = entries.filter_map(|entry| {
        let device = fs::canonicalize(entry.path().join("device")).ok()?;
        let info = fs::read_to_string(device.join("uevent")).ok()?;
        let field = |name: &str| info.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
        // Bus, vendor and product: 0003:0000054C:00000CE6
        let mut ids = field("HID_ID")?.split(':').skip(1).map(|id| u32::from_str_radix(id, 16).unwrap_or(0) as u16);
        // A USB device's own folder is above that of its interface: 3-2/3-2:1.3
        let interface = device.parent()?;
        let number = interface.file_name()?.to_str()?.rsplit_once('.').and_then(|(_, number)| number.parse().ok());
        let usb = |file: &str| {
            number?;
            Some(fs::read_to_string(interface.parent()?.join(file)).ok()?.trim().to_owned())
        };
        Some(HidDevice {
            path: format!("/dev/{}", entry.file_name().to_str()?),
            vendor_id: ids.next()?,
            product_id: ids.next()?,
            product: usb("product").or_else(|| field("HID_NAME").map(str::to_owned)).unwrap_or_default(),
            manufacturer: usb("manufacturer").unwrap_or_default(),
            interface: number.unwrap_or(-1),
        })
    }).collect();
    devices.sort_by(|a, b| a.path.len().cmp(&b.path.len()).then_with(|| a.path.cmp(&b.path)));
    devices
}

pub fn audio_sessions() -> Result<Value> {
    Ok(json!(linux_audio::sessions()?))
}

pub fn test_haptics(gain_percent: u16, _: HostPersonaMode) -> Result<()> {
    linux_audio::play_haptics_test(gain_percent)
}

pub fn test_speaker(sound: &Path, volume_percent: u16, _: HostPersonaMode) -> Result<()> {
    linux_audio::play_speaker_test(sound, volume_percent)
}

pub fn listen_to_mic(stopped: &dyn Fn() -> bool) -> Result<()> {
    linux_audio::listen_to_mic(stopped)
}

pub fn pair(cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(Stage)) -> Outcome {
    pairing::pair(cancelled, progress)
}

pub fn adapter_ready() -> Option<bool> {
    pairing::adapter_ready()
}

pub fn forget(address: &str) -> std::result::Result<(), String> {
    pairing::forget(address)
}

pub fn game_folders(home: &Path) -> Roots {
    Roots::linux(home)
}

/// Whether Steam grabs the controller's input.
pub fn steam_input_active(home: &Path) -> bool {
    app_core::steam_input::takes_over(home, Path::new("/"))
}

/// Lets WebKitGTK draw the interface as it was designed.
pub fn prepare_interface() {
    use gtk::prelude::{GtkSettingsExt, ObjectExt};
    if let Some(settings) = gtk::Settings::default() {
        // Letters fitted to the pixels would have their widths rounded.
        settings.set_gtk_xft_hinting(0);
        settings.set_gtk_xft_hintstyle(Some("hintnone"));
        // The style has its own scroll bars.
        settings.set_property("gtk-overlay-scrolling", false);
    }
}

pub fn config_home(home: &Path) -> PathBuf {
    let set = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|path| path.is_absolute());
    set.unwrap_or_else(|| home.join(".config"))
}

pub fn uses_vdsd() -> bool {
    true
}

pub fn os_name() -> String {
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    let name = release.lines().find_map(|line| line.strip_prefix("PRETTY_NAME="));
    name.map_or_else(|| "Linux".into(), |name| name.trim_matches('"').into())
}

pub fn kernel() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().into()
}

/// Whether this system still needs vdsd and its driver.
pub fn setup_needed(_resources: &Path) -> bool {
    app_core::setup::is_needed(Path::new("/sys/module"), app_core::setup::service_active)
}

fn autostart_file(config_home: &Path) -> PathBuf {
    config_home.join("autostart/opends5.desktop")
}

/// `None` when only the app's own setting knows.
pub fn starts_with_system(config_home: &Path) -> Option<bool> {
    Some(autostart_file(config_home).exists())
}

/// `launcher` is what starts the installed app; without one, only the entry
/// can be removed.
pub fn set_start_with_system(config_home: &Path, launcher: Option<&Path>, enabled: bool) -> Result<()> {
    let file = autostart_file(config_home);
    if !enabled {
        return match fs::remove_file(file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    let Some(launcher) = launcher else { return Ok(()) };
    fs::create_dir_all(file.parent().ok_or("no folder")?)?;
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=OpenDS5\nExec=\"{}\"\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        launcher.display(),
    );
    Ok(fs::write(file, entry)?)
}

/// The older app in Electron, if it runs with the same settings.
pub fn older_app_running(user_data: &Path) -> bool {
    // Chromium's lock is a link to "<host>-<process>".
    let lock = fs::read_link(user_data.join("SingletonLock")).ok();
    let process = lock.as_deref().and_then(Path::to_str).and_then(|lock| lock.rsplit_once('-')).map(|(_, id)| id);
    process.is_some_and(|id| {
        let program = fs::read_link(format!("/proc/{id}/exe")).unwrap_or_default();
        program.file_name().is_some_and(|name| name == "ds5-bridge")
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart() {
        let folder = std::env::temp_dir().join(format!("opends5-autostart-{}", std::process::id()));
        set_start_with_system(&folder, None, true).unwrap();
        assert_eq!(starts_with_system(&folder), Some(false));
        set_start_with_system(&folder, Some(Path::new("/usr/bin/opends5")), true).unwrap();
        assert_eq!(starts_with_system(&folder), Some(true));
        assert!(fs::read_to_string(autostart_file(&folder)).unwrap().contains("Exec=\"/usr/bin/opends5\"\n"));
        set_start_with_system(&folder, None, false).unwrap();
        set_start_with_system(&folder, None, false).unwrap();
        assert_eq!(starts_with_system(&folder), Some(false));
        fs::remove_dir_all(folder).unwrap();
    }
}
