// SPDX-License-Identifier: AGPL-3.0-only
//! Everything the user can set. Settings arrive as JSON, from the file or the
//! interface, and `normalize` turns any of it into valid settings: what is
//! missing or makes no sense becomes the default.

use crate::js;
use crate::protocol::{
    ChordStarter, HostPersonaMode, MAX_CHORDS, MuteButtonMode, MuteKeyboardBehavior,
    PollingRateMode, RemapButton, chord_allowed,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use std::collections::BTreeMap;

pub const DEFAULT_PROFILE_ID: &str = "default";
/// Where changes to the built-in default profile go.
pub const CUSTOM_PROFILE_ID: &str = "custom";
const MAX_ID: usize = 64;
const MAX_NAME: usize = 48;
const MAX_CHORD_NAME: usize = 16;
const MAX_CHORD_FUNCTIONS: usize = 64;
const MAX_KEYS: usize = 4;

/// The profile that holds a game's own settings is named after the game's
/// trigger profile.
const GAME_PREFIX: &str = "game:";

pub fn game_settings_id(trigger_profile_id: &str) -> String {
    format!("{GAME_PREFIX}{trigger_profile_id}")
}

pub fn is_game_settings_id(id: &str) -> bool {
    id.starts_with(GAME_PREFIX)
}

macro_rules! choices {
    ($($(#[$doc:meta])* $name:ident { $first:ident $(, $other:ident)* })*) => {$(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name { #[default] $first $(, $other)* }
    )*};
}

choices! {
    // The first is the default.
    Preset { Balanced, Custom, Quiet, NoSpeaker, NoHaptics, NoTriggers, LightsOff }
    UiTheme { Dark, Light, BubbleGum, Pomegranate, Kiwi }
    TriggerTestMode { Feedback, Weapon, Vibration }
    HapticsMode { Mix, Replace }
    BassFocus { Balanced, Deep, Punchy, Wide }
    HapticsResponse { Balanced, Subtle, Strong }
    HapticsAttack { Balanced, Soft, Fast, Sharp }
    HapticsRelease { Balanced, Tight, Smooth, Long }
    MediaAction { PlayPause, NextTrack, PreviousTrack, Mute, VolumeUp, VolumeDown }
    SettingAction {
        SleepController, ToggleAudioHaptics, ToggleLightbarOverride, ToggleMicMute,
        PersonaDualsense, PersonaDs4, PersonaXbox, SpeakerDown, SpeakerUp, MicDown, MicUp,
        HapticsDown, HapticsUp, RumbleDown, RumbleUp, TriggersDown, TriggersUp,
        LightingDown, LightingUp
    }
}

/// What audio the audio-reactive haptics follow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HapticsSource {
    ControllerAudio,
    #[default]
    SystemAudio,
    #[serde(untagged)]
    App(AppSession),
}

/// The audio of one program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "app-session", rename_all = "camelCase")]
pub struct AppSession {
    pub process_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_instance_identifier: Option<String>,
}

/// The settings that belong to a controller profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSettings {
    pub haptics_enabled: bool,
    pub haptics_gain_percent: u16,
    pub feedback_boost_enabled: bool,
    pub classic_rumble_enabled: bool,
    pub classic_rumble_gain_percent: u16,
    pub classic_rumble_v1_enabled: bool,
    pub adaptive_triggers_enabled: bool,
    pub trigger_effect_intensity_percent: u16,
    pub trigger_test_mode: TriggerTestMode,
    pub speaker_enabled: bool,
    pub speaker_volume_percent: u16,
    pub mic_volume_percent: u16,
    pub mic_muted: bool,
    pub audio_reactive_haptics_enabled: bool,
    pub audio_reactive_haptics_source: HapticsSource,
    pub audio_reactive_haptics_mode: HapticsMode,
    pub audio_reactive_haptics_gain_percent: u16,
    pub audio_reactive_haptics_bass_focus: BassFocus,
    pub audio_reactive_haptics_response: HapticsResponse,
    pub audio_reactive_haptics_attack: HapticsAttack,
    pub audio_reactive_haptics_release: HapticsRelease,
    pub lightbar_enabled: bool,
    /// `#rrggbb`
    pub lightbar_color: String,
    pub lightbar_brightness_percent: u16,
    pub lightbar_override_enabled: bool,
    pub mute_button_mode: MuteButtonMode,
    pub mute_keyboard_usage: u16,
    pub mute_keyboard_modifiers: u16,
    pub mute_keyboard_behavior: MuteKeyboardBehavior,
    pub mute_keyboard_chord_starter_enabled: bool,
    pub sleep_keybind_enabled: bool,
    pub speaker_volume_shortcut_enabled: bool,
    pub polling_rate_mode: PollingRateMode,
    pub host_persona_mode: HostPersonaMode,
    pub duplex_mic_enabled: bool,
    pub controller_power_saving_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerProfile {
    pub id: String,
    pub name: String,
    pub settings: ProfileSettings,
}

pub type RemapMap = BTreeMap<RemapButton, RemapButton>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemapProfile {
    pub id: String,
    pub name: String,
    pub mappings: RemapMap,
}

/// Something a chord can do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChordFunction {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub kind: ChordKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum ChordKind {
    Keyboard { keys: Vec<String> },
    Media { action: MediaAction },
    ControllerSetting { action: SettingAction, step_percent: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "chord", rename_all = "camelCase")]
pub struct ChordAssignment {
    pub id: String,
    pub starter: ChordStarter,
    pub button: RemapButton,
    pub function_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub selected_preset_id: Preset,
    pub ui_scale_percent: u16,
    pub ui_theme_preset: UiTheme,
    pub launch_at_startup_enabled: bool,
    pub start_minimized_enabled: bool,
    /// PS + D-pad left/right goes through the user's controller profiles.
    pub profile_shortcut_enabled: bool,
    /// Light the Mute button while the mic is off.
    pub mute_led_enabled: bool,
    /// Bit 0: noise cancelling, bit 1: echo cancelling.
    pub mic_processing: u8,
    /// Speaker gain while the mic is open; 0 keeps the speaker's gain.
    pub mic_speaker_gain_level: u8,
    /// Boost of the built-in speaker; headphones are not boosted.
    pub speaker_boost_db: u8,
    /// Selected when the app starts; empty keeps the last used one.
    pub startup_controller_profile_id: String,
    /// Trigger profile id → the controller profile to use while that game runs,
    /// instead of the game's own settings.
    pub game_profile_links: BTreeMap<String, String>,
    pub setup_skipped: bool,
    pub steam_grid_db_api_key: String,
    pub show_battery_percent_tray_icon: bool,
    pub auto_update_check_enabled: bool,
    pub last_update_check_at: Number,
    pub skipped_update_versions: Vec<String>,
    pub installed_module_source_hash: String,
    pub haptics_buffer_length: u16,
    /// vdsd picks the buffer length; `haptics_buffer_length` counts when off.
    pub haptics_buffer_auto: bool,
    pub speaker_gain_level: u8,
    pub led_enabled: bool,
    pub player_led_enabled: bool,
    pub idle_disconnect_enabled: bool,
    pub idle_disconnect_timeout_minutes: u8,
    pub usb_suspend_disconnect_enabled: bool,
    pub notify_controller_connection: bool,
    pub notify_low_battery: bool,
    pub notify_charge_complete: bool,
    pub notify_weak_signal: bool,
    pub steam_input_notice_dismissed: bool,
    pub lightbar_battery_warning_enabled: bool,
    pub touchpad_mouse_enabled: bool,
    /// The settings in use; the selected profile holds the same.
    #[serde(flatten)]
    pub profile: ProfileSettings,
    pub selected_controller_profile_id: String,
    pub controller_profiles: Vec<ControllerProfile>,
    /// The user deleted the default profile. It returns when no other is left.
    pub default_controller_profile_deleted: bool,
    pub selected_button_remapping_profile_id: String,
    pub button_remapping_profiles: Vec<RemapProfile>,
    pub button_remapping_draft: RemapMap,
    pub chord_functions: Vec<ChordFunction>,
    pub chord_assignments: Vec<ChordAssignment>,
}

/// An object whose fields may be missing or anything.
struct Fields<'a>(Option<&'a Map<String, Value>>);

impl<'a> Fields<'a> {
    fn of(value: &'a Value) -> Self {
        Self(value.as_object())
    }
    fn get(&self, key: &str) -> Option<&'a Value> {
        self.0?.get(key)
    }
    fn str(&self, key: &str) -> Option<&'a str> {
        self.get(key)?.as_str()
    }
    fn list(&self, key: &str) -> &'a [Value] {
        self.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
    }
    fn bool(&self, key: &str, default: bool) -> bool {
        self.get(key).and_then(Value::as_bool).unwrap_or(default)
    }
    /// Rounded and brought into the range.
    fn number(&self, key: &str, min: u16, max: u16, default: u16) -> u16 {
        let number = self.get(key).and_then(Value::as_f64);
        number.map_or(default, |n| js::round(n).clamp(min.into(), max.into()) as u16)
    }
    /// Only an integer inside the range.
    fn level(&self, key: &str, min: u8, max: u8, default: u8) -> u8 {
        let level = self.get(key).and_then(js::integer).and_then(|n| u8::try_from(n).ok());
        level.filter(|level| (min..=max).contains(level)).unwrap_or(default)
    }
    fn choice<T: DeserializeOwned + Default>(&self, key: &str) -> T {
        self.option(key).unwrap_or_default()
    }
    fn option<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        T::deserialize(self.get(key).filter(|value| value.is_string())?).ok()
    }
    /// Trimmed; `None` when nothing is left.
    fn text(&self, key: &str) -> Option<&'a str> {
        self.str(key).map(js::trim).filter(|text| !text.is_empty())
    }
    fn owned(&self, key: &str) -> Option<String> {
        self.text(key).map(str::to_owned)
    }
    fn id(&self) -> Option<String> {
        self.text("id").map(|id| js::truncate(id, MAX_ID).to_owned())
    }
    fn name(&self) -> String {
        js::truncate(self.text("name").unwrap_or("Custom Profile"), MAX_NAME).to_owned()
    }
}

fn haptics_source(value: Option<&Value>) -> HapticsSource {
    let Some(value) = value else { return HapticsSource::default() };
    match value.as_str() {
        Some("controller-audio") => return HapticsSource::ControllerAudio,
        Some(_) => return HapticsSource::default(),
        None => {}
    }
    let fields = Fields::of(value);
    if fields.str("kind") != Some("app-session") {
        return HapticsSource::default();
    }
    let session = AppSession {
        process_id: fields.get("processId").and_then(Value::as_f64).map_or(0, |id| js::round(id) as u64),
        display_name: fields.owned("displayName"),
        executable_name: fields.owned("executableName"),
        process_path: fields.owned("processPath"),
        session_identifier: fields.owned("sessionIdentifier"),
        session_instance_identifier: fields.owned("sessionInstanceIdentifier"),
    };
    let known = session.process_id > 0
        || session.process_path.is_some()
        || session.executable_name.is_some();
    if known { HapticsSource::App(session) } else { HapticsSource::default() }
}

fn color(value: Option<&str>) -> String {
    let digits = value.and_then(|value| value.strip_prefix('#'));
    match digits {
        Some(digits) if digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()) => {
            format!("#{}", digits.to_ascii_lowercase())
        }
        _ => "#0000ff".into(),
    }
}

impl ProfileSettings {
    fn normalize(fields: &Fields) -> Self {
        Self {
            haptics_enabled: fields.bool("hapticsEnabled", true),
            haptics_gain_percent: fields.number("hapticsGainPercent", 0, 500, 100),
            feedback_boost_enabled: fields.bool("feedbackBoostEnabled", false),
            classic_rumble_enabled: fields.bool("classicRumbleEnabled", true),
            classic_rumble_gain_percent: fields.number("classicRumbleGainPercent", 0, 500, 100),
            classic_rumble_v1_enabled: fields.bool("classicRumbleV1Enabled", false),
            adaptive_triggers_enabled: fields.bool("adaptiveTriggersEnabled", true),
            trigger_effect_intensity_percent: fields.number("triggerEffectIntensityPercent", 0, 100, 100),
            trigger_test_mode: fields.choice("triggerTestMode"),
            speaker_enabled: fields.bool("speakerEnabled", true),
            speaker_volume_percent: fields.number("speakerVolumePercent", 0, 100, 100),
            mic_volume_percent: fields.number("micVolumePercent", 0, 100, 100),
            mic_muted: fields.bool("micMuted", false),
            audio_reactive_haptics_enabled: fields.bool("audioReactiveHapticsEnabled", false),
            audio_reactive_haptics_source: haptics_source(fields.get("audioReactiveHapticsSource")),
            audio_reactive_haptics_mode: fields.choice("audioReactiveHapticsMode"),
            audio_reactive_haptics_gain_percent: fields.number("audioReactiveHapticsGainPercent", 0, 200, 100),
            audio_reactive_haptics_bass_focus: fields.choice("audioReactiveHapticsBassFocus"),
            audio_reactive_haptics_response: fields.choice("audioReactiveHapticsResponse"),
            audio_reactive_haptics_attack: fields.choice("audioReactiveHapticsAttack"),
            audio_reactive_haptics_release: fields.choice("audioReactiveHapticsRelease"),
            lightbar_enabled: fields.bool("lightbarEnabled", true),
            lightbar_color: color(fields.str("lightbarColor")),
            lightbar_brightness_percent: fields.number("lightbarBrightnessPercent", 0, 100, 100),
            lightbar_override_enabled: fields.bool("lightbarOverrideEnabled", false),
            mute_button_mode: fields.choice("muteButtonMode"),
            mute_keyboard_usage: fields.number("muteKeyboardUsage", 1, 0x73, 0x68),
            mute_keyboard_modifiers: fields.number("muteKeyboardModifiers", 0, 0x0f, 0),
            mute_keyboard_behavior: fields.choice("muteKeyboardBehavior"),
            mute_keyboard_chord_starter_enabled: fields.bool("muteKeyboardChordStarterEnabled", false),
            sleep_keybind_enabled: fields.bool("sleepKeybindEnabled", false),
            speaker_volume_shortcut_enabled: fields.bool("speakerVolumeShortcutEnabled", false),
            polling_rate_mode: fields.choice("pollingRateMode"),
            host_persona_mode: fields.choice("hostPersonaMode"),
            duplex_mic_enabled: fields.bool("duplexMicEnabled", true),
            controller_power_saving_enabled: fields.bool("controllerPowerSavingEnabled", false),
        }
    }
}

impl Default for ProfileSettings {
    fn default() -> Self {
        Self::normalize(&Fields(None))
    }
}

impl Default for ControllerProfile {
    fn default() -> Self {
        Self {
            id: DEFAULT_PROFILE_ID.into(),
            name: "Default".into(),
            settings: ProfileSettings::default(),
        }
    }
}

impl ControllerProfile {
    fn normalize(value: &Value) -> Option<Self> {
        let fields = Fields::of(value);
        let settings = fields.get("settings").unwrap_or(&Value::Null);
        Some(Self {
            id: fields.id()?,
            name: fields.name(),
            settings: ProfileSettings::normalize(&Fields::of(settings)),
        })
    }

    /// One the user picks from the list, not one that belongs to a game.
    pub fn is_users(&self) -> bool {
        !is_game_settings_id(&self.id)
    }
}

impl Default for RemapProfile {
    fn default() -> Self {
        Self {
            id: DEFAULT_PROFILE_ID.into(),
            name: "Default".into(),
            mappings: remap_map(&Value::Null),
        }
    }
}

impl RemapProfile {
    fn normalize(value: &Value) -> Option<Self> {
        let fields = Fields::of(value);
        Some(Self {
            id: fields.id()?,
            name: fields.name(),
            mappings: remap_map(fields.get("mappings").unwrap_or(&Value::Null)),
        })
    }
}

/// Every button, mapped to itself unless the value says otherwise.
fn remap_map(value: &Value) -> RemapMap {
    let fields = Fields::of(value);
    let target = |button: RemapButton| {
        let key = serde_json::to_value(button).expect("a button's name");
        fields.option(key.as_str().unwrap_or_default()).unwrap_or(button)
    };
    RemapButton::ALL.iter().map(|&button| (button, target(button))).collect()
}

/// Of items with the same id the last one counts, in the place of the first.
fn unique<T>(items: impl Iterator<Item = T>, id: impl Fn(&T) -> &str) -> Vec<T> {
    let mut unique: Vec<T> = Vec::new();
    for item in items {
        match unique.iter_mut().find(|other| id(other) == id(&item)) {
            Some(other) => *other = item,
            None => unique.push(item),
        }
    }
    unique
}

pub(crate) fn has_other_user_profile(profiles: &[ControllerProfile]) -> bool {
    profiles.iter().any(|profile| profile.id != DEFAULT_PROFILE_ID && profile.is_users())
}

/// The profile to use when the selected one is gone.
pub(crate) fn first_user_profile(profiles: &[ControllerProfile]) -> Option<&ControllerProfile> {
    profiles.iter().find(|profile| profile.is_users()).or(profiles.first())
}

fn controller_profiles(list: &[Value], default_deleted: bool) -> Vec<ControllerProfile> {
    let others = list.iter()
        .filter_map(ControllerProfile::normalize)
        .filter(|profile| profile.id != DEFAULT_PROFILE_ID);
    let mut profiles = unique(others, |profile| &profile.id);
    if !(default_deleted && has_other_user_profile(&profiles)) {
        profiles.insert(0, ControllerProfile::default());
    }
    profiles
}

fn remap_profiles(list: &[Value]) -> Vec<RemapProfile> {
    let others = list.iter()
        .filter_map(RemapProfile::normalize)
        .filter(|profile| profile.id != DEFAULT_PROFILE_ID);
    unique([RemapProfile::default()].into_iter().chain(others), |profile| &profile.id)
}

/// How much a chord changes a setting when it does not say.
fn default_step(action: SettingAction) -> f64 {
    use SettingAction::*;
    match action {
        HapticsDown | HapticsUp | RumbleDown | RumbleUp => 20.0,
        _ => 10.0,
    }
}

fn chord_id(fields: &Fields, kind: &str, index: usize) -> String {
    fields.id().unwrap_or_else(|| format!("{kind}-{}", index + 1))
}

fn chord_function(index: usize, value: &Value) -> Option<ChordFunction> {
    let fields = Fields::of(value);
    let (default_name, kind) = match fields.str("type")? {
        "keyboard" => {
            let keys: Vec<_> = fields.list("keys").iter()
                .filter_map(|key| key.as_str().map(js::trim))
                .filter(|key| !key.is_empty())
                .map(|key| js::truncate(key, 24).to_owned())
                .take(MAX_KEYS)
                .collect();
            if keys.is_empty() {
                return None;
            }
            ("Shortcut", ChordKind::Keyboard { keys })
        }
        "media" => ("Media", ChordKind::Media { action: fields.choice("action") }),
        "controller-setting" => {
            let action = fields.choice("action");
            let step = js::to_number(fields.get("stepPercent")).unwrap_or(default_step(action));
            let step_percent = js::round(step).clamp(1.0, 100.0) as u16;
            ("Setting", ChordKind::ControllerSetting { action, step_percent })
        }
        _ => return None,
    };
    let name = js::truncate(fields.text("name").unwrap_or(default_name), MAX_CHORD_NAME);
    Some(ChordFunction { id: chord_id(&fields, "function", index), name: name.into(), kind })
}

fn chord_assignment(index: usize, value: &Value, functions: &[ChordFunction]) -> Option<ChordAssignment> {
    let fields = Fields::of(value);
    let function = fields.str("functionId")?;
    let starter = fields.option("starter")?;
    let button = fields.option::<RemapButton>("button")?;
    let valid = fields.str("kind") == Some("chord")
        && functions.iter().any(|other| other.id == function)
        && button.chord_assignable()
        && chord_allowed(starter, button);
    valid.then(|| ChordAssignment {
        id: chord_id(&fields, "assignment", index),
        starter,
        button,
        function_id: function.into(),
    })
}

fn game_links(value: Option<&Value>) -> BTreeMap<String, String> {
    let valid = |id: &str| (1..=200).contains(&js::length(id));
    let links = value.and_then(Value::as_object).into_iter().flatten();
    links
        .filter_map(|(game, profile)| Some((game.clone(), profile.as_str()?.to_owned())))
        .filter(|(game, profile)| valid(game) && valid(profile))
        .collect()
}

impl Settings {
    pub fn normalize(value: &Value) -> Self {
        let fields = Fields::of(value);
        let controller_profiles = controller_profiles(
            fields.list("controllerProfiles"),
            fields.bool("defaultControllerProfileDeleted", false),
        );
        let selected = fields.str("selectedControllerProfileId")
            .filter(|id| controller_profiles.iter().any(|profile| profile.id == *id))
            .or(first_user_profile(&controller_profiles).map(|profile| profile.id.as_str()))
            .unwrap_or(DEFAULT_PROFILE_ID);
        let button_remapping_profiles = remap_profiles(fields.list("buttonRemappingProfiles"));
        let selected_remapping = fields.str("selectedButtonRemappingProfileId")
            .filter(|id| button_remapping_profiles.iter().any(|profile| profile.id == *id))
            .unwrap_or(DEFAULT_PROFILE_ID);
        let functions = fields.list("chordFunctions").iter().enumerate();
        let mut chord_functions = unique(
            functions.filter_map(|(index, function)| chord_function(index, function)),
            |function| &function.id,
        );
        chord_functions.truncate(MAX_CHORD_FUNCTIONS);
        let chord_assignments = fields.list("chordAssignments").iter().enumerate()
            .filter_map(|(index, value)| chord_assignment(index, value, &chord_functions))
            .take(MAX_CHORDS)
            .collect();
        let scale = fields.get("uiScalePercent").and_then(js::integer);
        let startup = fields.str("startupControllerProfileId").filter(|id| js::length(id) <= 200);
        let versions = fields.list("skippedUpdateVersions").iter().filter_map(Value::as_str);
        Self {
            selected_preset_id: fields.choice("selectedPresetId"),
            ui_scale_percent: match scale {
                Some(scale @ (75 | 125 | 150)) => scale as u16,
                _ => 100,
            },
            ui_theme_preset: fields.choice("uiThemePreset"),
            launch_at_startup_enabled: fields.bool("launchAtStartupEnabled", false),
            start_minimized_enabled: fields.bool("startMinimizedEnabled", false),
            profile_shortcut_enabled: fields.bool("profileShortcutEnabled", false),
            mute_led_enabled: fields.bool("muteLedEnabled", true),
            mic_processing: fields.level("micProcessing", 0, 3, 2),
            mic_speaker_gain_level: fields.level("micSpeakerGainLevel", 0, 7, 0),
            speaker_boost_db: fields.level("speakerBoostDb", 1, 18, 6),
            startup_controller_profile_id: startup.unwrap_or_default().into(),
            game_profile_links: game_links(fields.get("gameProfileLinks")),
            setup_skipped: fields.bool("setupSkipped", false),
            steam_grid_db_api_key: js::truncate(fields.text("steamGridDbApiKey").unwrap_or_default(), 128).into(),
            show_battery_percent_tray_icon: fields.bool("showBatteryPercentTrayIcon", false),
            auto_update_check_enabled: fields.bool("autoUpdateCheckEnabled", true),
            last_update_check_at: fields.get("lastUpdateCheckAt").and_then(js::number).unwrap_or(0.into()),
            skipped_update_versions: versions.filter(|v| !v.is_empty()).map(str::to_owned).collect(),
            installed_module_source_hash: fields.str("installedModuleSourceHash").unwrap_or_default().into(),
            haptics_buffer_length: fields.number("hapticsBufferLength", 16, 128, 64),
            haptics_buffer_auto: fields.bool("hapticsBufferAuto", true),
            speaker_gain_level: fields.number("speakerGainLevel", 1, 7, 1) as u8,
            led_enabled: fields.bool("ledEnabled", true),
            player_led_enabled: fields.bool("playerLedEnabled", true),
            idle_disconnect_enabled: fields.bool("idleDisconnectEnabled", true),
            idle_disconnect_timeout_minutes: fields.number("idleDisconnectTimeoutMinutes", 1, 120, 15) as u8,
            usb_suspend_disconnect_enabled: fields.bool("usbSuspendDisconnectEnabled", true),
            notify_controller_connection: fields.bool("notifyControllerConnection", false),
            notify_low_battery: fields.bool("notifyLowBattery", false),
            notify_charge_complete: fields.bool("notifyChargeComplete", false),
            notify_weak_signal: fields.bool("notifyWeakSignal", false),
            steam_input_notice_dismissed: fields.bool("steamInputNoticeDismissed", false),
            lightbar_battery_warning_enabled: fields.bool("lightbarBatteryWarningEnabled", false),
            touchpad_mouse_enabled: fields.bool("touchpadMouseEnabled", true),
            profile: ProfileSettings::normalize(&fields),
            selected_controller_profile_id: selected.into(),
            default_controller_profile_deleted: !controller_profiles.iter()
                .any(|profile| profile.id == DEFAULT_PROFILE_ID),
            controller_profiles,
            selected_button_remapping_profile_id: selected_remapping.into(),
            button_remapping_profiles,
            button_remapping_draft: remap_map(fields.get("buttonRemappingDraft").unwrap_or(&Value::Null)),
            chord_functions,
            chord_assignments,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self::normalize(&Value::Null)
    }
}
