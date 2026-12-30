// SPDX-License-Identifier: AGPL-3.0-only
//! The interface's calls, by the names it uses.

use super::*;
use crate::protocol::RemapButton;
use serde::de::DeserializeOwned;

/// Settings that are only saved.
const SAVED: [(&str, &str); 11] = [
    ("setUiScalePercent", "uiScalePercent"),
    ("setUiThemePreset", "uiThemePreset"),
    ("setLaunchAtStartupEnabled", "launchAtStartupEnabled"),
    ("setStartMinimizedEnabled", "startMinimizedEnabled"),
    ("setShowBatteryPercentTrayIcon", "showBatteryPercentTrayIcon"),
    ("setAutoUpdateCheckEnabled", "autoUpdateCheckEnabled"),
    ("setNotifyControllerConnection", "notifyControllerConnection"),
    ("setNotifyChargeComplete", "notifyChargeComplete"),
    ("setNotifyWeakSignal", "notifyWeakSignal"),
    ("setSteamInputNoticeDismissed", "steamInputNoticeDismissed"),
    ("setSteamGridDbApiKey", "steamGridDbApiKey"),
];

struct Args<'a>(&'a [Value]);

impl<'a> Args<'a> {
    fn get(&self, index: usize) -> &'a Value {
        self.0.get(index).unwrap_or(&Value::Null)
    }
    fn on(&self, index: usize) -> bool {
        *self.get(index) == true
    }
    fn number(&self, index: usize) -> Result<f64> {
        self.get(index).as_f64().ok_or_else(|| format!("Not a number: {}", self.get(index)).into())
    }
    fn option(&self, index: usize) -> Option<&'a str> {
        self.get(index).as_str()
    }
    fn text(&self, index: usize) -> &'a str {
        self.option(index).unwrap_or_default()
    }
    /// The default for anything unknown.
    fn choice<T: DeserializeOwned + Default>(&self, index: usize) -> T {
        T::deserialize(self.get(index)).unwrap_or_default()
    }
}

impl<H: Host> Bridge<H> {
    /// Does what the interface asks. Returns whether the call is one of the
    /// bridge's; its answer is always the new snapshot.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<bool> {
        let args = Args(args);
        if let Some((_, setting)) = SAVED.iter().find(|(call, _)| *call == name) {
            self.save(json!({ *setting: args.get(0) }))?;
            return Ok(true);
        }
        match name {
            "setHapticsGain" => self.set_haptics_gain(args.number(0)?),
            "setHapticsEnabled" => self.set_haptics_enabled(args.on(0)),
            "setFeedbackBoostEnabled" => self.set_feedback_boost_enabled(args.on(0)),
            "setHapticsBufferLength" => self.set_haptics_buffer_length(args.number(0)?),
            "setHapticsBufferAuto" => self.set_haptics_buffer_auto(args.on(0)),
            "setClassicRumbleGain" => self.set_classic_rumble_gain(args.number(0)?),
            "setClassicRumbleEnabled" => self.set_classic_rumble_enabled(args.on(0)),
            "setClassicRumbleV1Enabled" => self.set_classic_rumble_v1_enabled(args.on(0)),
            "setTriggerEffectIntensity" => self.set_trigger_effect_intensity(args.number(0)?),
            "setTriggerTestMode" => self.set_trigger_test_mode(args.choice(0)),
            "setAdaptiveTriggersEnabled" => self.set_adaptive_triggers_enabled(args.on(0)),
            "setSpeakerVolume" => self.set_speaker_volume(args.number(0)?),
            "setSpeakerGainLevel" => self.set_speaker_gain_level(args.number(0)?),
            "setSpeakerEnabled" => self.set_speaker_enabled(args.on(0)),
            "setSpeakerBoostDb" => self.set_speaker_boost(args.number(0)?),
            "setMicVolume" => self.set_mic_volume(args.number(0)?),
            "setMicMute" => self.set_mic_mute(args.on(0)),
            "setMicProcessing" => self.set_mic_processing(args.number(0)?),
            "setMicSpeakerGainLevel" => self.set_mic_speaker_gain_level(args.number(0)?),
            "setDuplexMicEnabled" => self.set_mic_enabled(args.on(0)),
            "setAudioReactiveHapticsConfig" => self.set_audio_haptics_config(args.get(0)),
            "setLightbarColor" => self.set_lightbar_color(args.text(0), args.number(1)?),
            "setLightbarEnabled" => self.set_lightbar_enabled(args.on(0)),
            "setLightbarOverrideEnabled" => self.set_lightbar_override_enabled(args.on(0)),
            "setLightbarBatteryWarningEnabled" => self.set_battery_warning_enabled(args.on(0)),
            "setMuteButtonAction" => self.set_mute_button_action(
                args.choice(0), args.number(1)?, args.number(2)?, args.choice(3), args.on(4),
            ),
            "setMuteLedEnabled" => self.set_mute_led_enabled(args.on(0)),
            "setLedEnabled" => self.set_led_enabled(args.on(0)),
            "setPlayerLedEnabled" => self.set_player_led_enabled(args.on(0)),
            "setIdleDisconnectEnabled" => self.set_idle_disconnect_enabled(args.on(0)),
            "setIdleDisconnectTimeoutMinutes" => self.set_idle_disconnect_timeout(args.number(0)?),
            "setUsbSuspendDisconnectEnabled" => self.set_usb_suspend_disconnect_enabled(args.on(0)),
            "setSleepKeybindEnabled" => self.set_sleep_keybind_enabled(args.on(0)),
            "setSpeakerVolumeShortcutEnabled" => self.set_speaker_volume_shortcut_enabled(args.on(0)),
            "setProfileShortcutEnabled" => self.set_profile_shortcut_enabled(args.on(0)),
            "setControllerPowerSavingEnabled" => self.set_power_saving_enabled(args.on(0)),
            "setPollingRateMode" => self.set_polling_rate(args.choice(0)),
            "setHostPersonaMode" => self.set_persona(args.choice(0)),
            "setTouchpadMouseEnabled" => self.set_touchpad_mouse_enabled(args.on(0)),
            "setNotifyLowBattery" => self.set_notify_low_battery(args.on(0)),
            "setStartupControllerProfileId" => self.set_startup_profile(args.text(0)),
            "sleepController" => self.sleep_controller(),
            "testClassicRumble" => self.test_classic_rumble(),
            "testAdaptiveTriggers" => {
                self.test_triggers(args.option(0).map(|_| args.choice(0)), args.choice(1))
            }
            "previewAdaptiveTriggerEffect" => self.preview_trigger_effect(args.get(0)),
            "resetAdaptiveTriggers" => self.reset(),
            "restoreDefaults" => self.restore_defaults(),
            "applyPreset" => self.apply_preset(args.choice(0)),
            "selectControllerProfile" => self.select_controller_profile(args.text(0)),
            "saveControllerProfile" => self.save_controller_profile(args.option(0)),
            "updateControllerProfile" => self.update_controller_profile(args.text(0)),
            "renameControllerProfile" => self.rename_controller_profile(args.text(0), args.text(1)),
            "deleteControllerProfile" => self.delete_controller_profile(args.text(0)),
            "setButtonRemap" => {
                let button = |index| RemapButton::deserialize(args.get(index));
                self.set_button_remap(button(0)?, button(1)?)
            }
            "selectButtonRemappingProfile" => self.select_remapping_profile(args.text(0)),
            "saveButtonRemappingProfile" => self.save_remapping_profile(args.option(0)),
            "updateButtonRemappingProfile" => self.update_remapping_profile(args.text(0)),
            "renameButtonRemappingProfile" => self.rename_remapping_profile(args.text(0), args.text(1)),
            "deleteButtonRemappingProfile" => self.delete_remapping_profile(args.text(0)),
            "restoreButtonRemappingDefaults" => self.restore_remapping_defaults(),
            "setChordConfiguration" => {
                self.set_chords(Some(args.get(0).clone()), Some(args.get(1).clone()))
            }
            "setChordFunctions" => self.set_chords(Some(args.get(0).clone()), None),
            "setChordAssignments" => self.set_chords(None, Some(args.get(0).clone())),
            "setGameProfileLink" => self.link_game(args.text(0), args.option(1)),
            _ => return Ok(false),
        }?;
        Ok(true)
    }
}
