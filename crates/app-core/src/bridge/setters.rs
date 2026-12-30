// SPDX-License-Identifier: AGPL-3.0-only
//! What the interface and the shortcuts can change.

use super::*;
use crate::js::round;
use crate::settings::{Preset, TriggerTestMode};
use crate::settings_store::merged;
use crate::protocol::{MUTE_KEYBOARD_MODIFIER_MASK, PollingRateMode, RemapButton};

fn percent(value: f64, max: u16) -> u16 {
    round(value).clamp(0.0, max.into()) as u16
}

/// `None` when the step changes nothing.
fn step(value: u16, step: i32, max: u16) -> Option<f64> {
    let next = (i32::from(value) + step).clamp(0, max.into());
    (next != i32::from(value)).then_some(next.into())
}

fn preset_settings(preset: Preset) -> Value {
    match preset {
        Preset::Custom => Value::Null,
        Preset::Balanced => json!({
            "hapticsEnabled": true, "hapticsGainPercent": 100, "feedbackBoostEnabled": false,
            "classicRumbleEnabled": true, "classicRumbleGainPercent": 100,
            "speakerEnabled": true, "speakerVolumePercent": 100,
            "adaptiveTriggersEnabled": true, "triggerEffectIntensityPercent": 100,
            "lightbarEnabled": true, "lightbarColor": "#0000ff", "lightbarBrightnessPercent": 100,
            "lightbarOverrideEnabled": false, "muteButtonMode": "normal", "muteKeyboardBehavior": "tap",
        }),
        Preset::Quiet => json!({
            "hapticsEnabled": false, "classicRumbleEnabled": false, "speakerEnabled": false,
            "adaptiveTriggersEnabled": false, "lightbarEnabled": true,
            "lightbarBrightnessPercent": 35, "lightbarOverrideEnabled": true, "muteButtonMode": "quiet",
        }),
        Preset::NoSpeaker => json!({ "speakerEnabled": false }),
        Preset::NoHaptics => json!({ "hapticsEnabled": false, "classicRumbleEnabled": false }),
        Preset::NoTriggers => json!({ "adaptiveTriggersEnabled": false, "triggerEffectIntensityPercent": 0 }),
        Preset::LightsOff => json!({ "lightbarEnabled": false, "lightbarOverrideEnabled": true }),
    }
}

/// An effect as the trigger test sends it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    mode: TriggerTestMode,
    target: Target,
    start_percent: f64,
    wall_percent: f64,
    force_percent: f64,
}

fn test_value(mode: TriggerTestMode, target: Target) -> u16 {
    mode as u16 | (target as u16) << 8
}

impl<H: Host> Bridge<H> {
    /// Changes settings that need nothing else.
    pub fn save(&mut self, update: Value) -> Result<()> {
        self.store.update(update)?;
        Ok(())
    }

    /// Changes settings that presets cover.
    pub(super) fn custom(&mut self, mut update: Value) -> Result<()> {
        update["selectedPresetId"] = json!(Preset::Custom);
        self.save(update)
    }

    fn connected(&self) -> bool {
        self.state == State::Connected
    }

    /// The settings as they would be after the update.
    fn with(&self, update: Value) -> Settings {
        Settings::normalize(&merged(self.settings(), update))
    }

    /// Changes a setting, then tells vdsd if it is there.
    fn save_and_send(&mut self, update: Value, command: Command, value: impl FnOnce(&Settings) -> u16) -> Result<()> {
        self.save(update)?;
        if self.connected() && self.vdsd {
            let value = value(self.settings());
            self.send(command, value, Expect::Accepted)?;
        }
        Ok(())
    }

    /// Changes a setting once the bridge accepted it.
    fn send_and_save(&mut self, command: Command, value: impl Into<u16>, update: Value) -> Result<()> {
        self.send(command, value, Expect::Changed)?;
        self.save(update)
    }

    fn send_and_save_custom(&mut self, command: Command, value: impl Into<u16>, update: Value) -> Result<()> {
        self.send(command, value, Expect::Changed)?;
        self.custom(update)
    }

    pub fn set_haptics_gain(&mut self, gain: f64) -> Result<()> {
        let value = percent(gain, feedback_gain_max(self.settings()));
        let mut update = json!({ "hapticsGainPercent": value });
        if value > 0 {
            update["hapticsEnabled"] = true.into();
        }
        let gain = self.haptics_gain(&self.with(update.clone()));
        self.send_and_save_custom(Command::SetHapticsGain, gain, update)
    }

    pub fn set_haptics_enabled(&mut self, enabled: bool) -> Result<()> {
        let update = json!({ "hapticsEnabled": enabled });
        let gain = self.haptics_gain(&self.with(update.clone()));
        self.send_and_save_custom(Command::SetHapticsGain, gain, update)?;
        if self.connected() {
            self.apply_audio_haptics(Expect::Changed)?;
        }
        self.update_audio_haptics()
    }

    pub fn set_haptics_buffer_length(&mut self, length: f64) -> Result<()> {
        let value = round(length).clamp(16.0, 128.0) as u16;
        let update = json!({ "hapticsBufferLength": value, "hapticsBufferAuto": false });
        self.send_and_save(Command::SetHapticsBufferLength, value, update)
    }

    pub fn set_haptics_buffer_auto(&mut self, enabled: bool) -> Result<()> {
        let update = json!({ "hapticsBufferAuto": enabled });
        let length = self.haptics_buffer(&self.with(update.clone()));
        self.send_and_save(Command::SetHapticsBufferLength, length, update)
    }

    pub fn set_classic_rumble_gain(&mut self, gain: f64) -> Result<()> {
        let update = json!({ "classicRumbleGainPercent": percent(gain, feedback_gain_max(self.settings())) });
        let gain = self.rumble_gain(&self.with(update.clone()));
        self.send_and_save_custom(Command::SetClassicRumbleGain, gain, update)
    }

    pub fn set_classic_rumble_enabled(&mut self, enabled: bool) -> Result<()> {
        let update = json!({ "classicRumbleEnabled": enabled });
        let gain = self.rumble_gain(&self.with(update.clone()));
        self.send_and_save_custom(Command::SetClassicRumbleGain, gain, update)
    }

    pub fn set_classic_rumble_v1_enabled(&mut self, enabled: bool) -> Result<()> {
        self.send_and_save_custom(Command::SetClassicRumbleV1, enabled, json!({ "classicRumbleV1Enabled": enabled }))
    }

    pub fn set_feedback_boost_enabled(&mut self, enabled: bool) -> Result<()> {
        let mut update = json!({ "feedbackBoostEnabled": enabled });
        if !enabled {
            let settings = &self.settings().profile;
            update["hapticsGainPercent"] = settings.haptics_gain_percent.min(MAX_GAIN).into();
            update["classicRumbleGainPercent"] = settings.classic_rumble_gain_percent.min(MAX_GAIN).into();
        }
        self.save(update)?;
        if self.connected() {
            let settings = self.settings().clone();
            self.send(Command::SetHapticsGain, self.haptics_gain(&settings), Expect::Changed)?;
            self.send(Command::SetClassicRumbleGain, self.rumble_gain(&settings), Expect::Changed)?;
        }
        Ok(())
    }

    pub fn set_trigger_effect_intensity(&mut self, intensity: f64) -> Result<()> {
        let update = json!({ "triggerEffectIntensityPercent": percent(intensity, 100) });
        let intensity = self.trigger_intensity(&self.with(update.clone()));
        self.send_and_save_custom(Command::SetTriggerEffectIntensity, intensity, update)
    }

    pub fn set_trigger_test_mode(&mut self, mode: TriggerTestMode) -> Result<()> {
        self.custom(json!({ "triggerTestMode": mode }))
    }

    pub fn set_adaptive_triggers_enabled(&mut self, enabled: bool) -> Result<()> {
        let update = json!({ "adaptiveTriggersEnabled": enabled });
        let intensity = self.trigger_intensity(&self.with(update.clone()));
        self.send_and_save_custom(Command::SetTriggerEffectIntensity, intensity, update)?;
        if !enabled && self.connected() {
            self.send(Command::ResetAdaptiveTriggers, 0u16, Expect::Any)?;
        }
        Ok(())
    }

    pub fn set_speaker_volume(&mut self, volume: f64) -> Result<()> {
        let value = percent(volume, 100);
        if self.settings().profile.speaker_enabled {
            self.set_speaker_volume_now(value, Expect::Changed)?;
        }
        self.custom(json!({ "speakerVolumePercent": value }))?;
        if let Some(status) = &mut self.status {
            status.speaker_volume_percent = value;
        }
        Ok(())
    }

    pub fn set_speaker_gain_level(&mut self, level: f64) -> Result<()> {
        let value = round(level).clamp(1.0, 7.0) as u8;
        self.send_and_save(Command::SetSpeakerGain, value, json!({ "speakerGainLevel": value }))?;
        if let Some(status) = &mut self.status {
            status.speaker_gain_level = value;
        }
        Ok(())
    }

    pub fn set_speaker_enabled(&mut self, enabled: bool) -> Result<()> {
        let volume = if enabled { self.settings().profile.speaker_volume_percent } else { 0 };
        self.set_speaker_volume_now(volume, Expect::Changed)?;
        self.custom(json!({ "speakerEnabled": enabled }))
    }

    pub fn set_mic_volume(&mut self, volume: f64) -> Result<()> {
        let value = percent(volume, 100);
        self.send_and_save_custom(Command::SetMicVolume, value, json!({ "micVolumePercent": value }))
    }

    pub fn set_mic_mute(&mut self, muted: bool) -> Result<()> {
        if self.vdsd {
            return self.set_mic_enabled(!muted);
        }
        self.send_and_save_custom(Command::SetMicMute, muted, json!({ "micMuted": muted }))
    }

    /// The microphone switch.
    pub fn set_mic_enabled(&mut self, enabled: bool) -> Result<()> {
        // Muted while it starts or stops.
        if !enabled {
            self.send(Command::SetMicMute, true, Expect::Changed)?;
        }
        self.send(Command::SetDuplexEnabled, enabled, Expect::Changed)?;
        if enabled {
            self.send(Command::SetMicMute, false, Expect::Changed)?;
        }
        self.custom(json!({ "duplexMicEnabled": enabled, "micMuted": !enabled }))?;
        self.apply_mic_mute();
        self.read_audio_status();
        Ok(())
    }

    /// Changes the given fields of the haptics that follow audio.
    pub fn set_audio_haptics_config(&mut self, config: &Value) -> Result<()> {
        if !self.audio_haptics_supported() {
            return Err("Audio reactive haptics require updated bridge firmware.".into());
        }
        const FIELDS: [(&str, &str); 8] = [
            ("enabled", "audioReactiveHapticsEnabled"),
            ("source", "audioReactiveHapticsSource"),
            ("mode", "audioReactiveHapticsMode"),
            ("gainPercent", "audioReactiveHapticsGainPercent"),
            ("bassFocus", "audioReactiveHapticsBassFocus"),
            ("response", "audioReactiveHapticsResponse"),
            ("attack", "audioReactiveHapticsAttack"),
            ("release", "audioReactiveHapticsRelease"),
        ];
        let current = json!(self.settings().profile);
        let mut update = json!({});
        for (field, setting) in FIELDS {
            let value = config.get(field).filter(|value| !value.is_null());
            let value = value.filter(|value| field != "enabled" || value.is_boolean());
            update[setting] = value.unwrap_or(&current[setting]).clone();
        }
        // This only sets up the controller's own part. The rest works without
        // it, so a refusal must not keep the setting from changing.
        let (value, payload) = self.audio_haptics_command(&self.with(update.clone()));
        if let Err(error) = self.send_with(Command::SetAudioReactiveHaptics, value, &payload, Expect::Changed) {
            log::warn!("The controller refused the audio haptics settings: {error}");
        }
        self.custom(update)?;
        self.update_audio_haptics()
    }

    pub fn set_lightbar_color(&mut self, color: &str, brightness: f64) -> Result<()> {
        let update = json!({ "lightbarColor": color, "lightbarBrightnessPercent": percent(brightness, 100) });
        let next = self.with(update.clone());
        let [red, green, blue] = rgb(&next.profile.lightbar_color);
        let brightness = self.brightness(&next);
        self.send_with(Command::SetLightbarColor, brightness, &[red, green, blue], Expect::Changed)?;
        self.custom(update)?;
        if let Some(status) = &mut self.status {
            let brightness_percent = brightness as u8;
            status.lightbar_color = protocol::LightbarColor { red, green, blue, brightness_percent };
        }
        Ok(())
    }

    pub fn set_lightbar_override_enabled(&mut self, enabled: bool) -> Result<()> {
        self.send_and_save_custom(Command::SetLightbarOverride, enabled, json!({ "lightbarOverrideEnabled": enabled }))?;
        if let Some(status) = &mut self.status {
            status.lightbar_override_enabled = enabled;
        }
        Ok(())
    }

    pub fn set_lightbar_enabled(&mut self, enabled: bool) -> Result<()> {
        self.custom(json!({ "lightbarEnabled": enabled }))?;
        if self.connected() { self.apply_lightbar(Expect::Changed) } else { Ok(()) }
    }

    pub fn set_mute_button_action(
        &mut self,
        mode: MuteButtonMode,
        usage: f64,
        modifiers: f64,
        behavior: MuteKeyboardBehavior,
        chord_starter: bool,
    ) -> Result<()> {
        let usage = round(usage).clamp(1.0, 0x73.into()) as u8;
        let modifiers = round(modifiers).clamp(0.0, MUTE_KEYBOARD_MODIFIER_MASK.into()) as u8;
        let chord_starter = mode == MuteButtonMode::Keyboard && chord_starter;
        let options = mute_key_options(modifiers.into(), behavior, chord_starter);
        self.send_with(Command::SetMuteButtonAction, mode as u16, &[usage, options], Expect::Changed)?;
        self.custom(json!({
            "muteButtonMode": mode,
            "muteKeyboardUsage": usage,
            "muteKeyboardModifiers": modifiers,
            "muteKeyboardBehavior": behavior,
            "muteKeyboardChordStarterEnabled": chord_starter,
        }))?;
        if let Some(status) = &mut self.status {
            status.mute_button_mode = mode;
            status.mute_keyboard_usage = usage;
            status.mute_keyboard_modifiers = modifiers;
            status.mute_keyboard_behavior = behavior;
            status.mute_keyboard_chord_starter_enabled = chord_starter;
        }
        Ok(())
    }

    pub fn set_led_enabled(&mut self, enabled: bool) -> Result<()> {
        self.send_and_save(Command::SetLedEnabled, enabled, json!({ "ledEnabled": enabled }))
    }

    pub fn set_player_led_enabled(&mut self, enabled: bool) -> Result<()> {
        self.send_and_save(Command::SetPlayerLedEnabled, enabled, json!({ "playerLedEnabled": enabled }))
    }

    pub fn set_idle_disconnect_enabled(&mut self, enabled: bool) -> Result<()> {
        self.send_and_save(Command::SetIdleDisconnectEnabled, enabled, json!({ "idleDisconnectEnabled": enabled }))
    }

    pub fn set_idle_disconnect_timeout(&mut self, minutes: f64) -> Result<()> {
        let value = round(minutes).clamp(1.0, 120.0) as u8;
        let update = json!({ "idleDisconnectTimeoutMinutes": value });
        self.send_and_save(Command::SetIdleDisconnectTimeout, value, update)?;
        if let Some(status) = &mut self.status {
            status.idle_disconnect_timeout_minutes = value.into();
        }
        Ok(())
    }

    pub fn set_usb_suspend_disconnect_enabled(&mut self, enabled: bool) -> Result<()> {
        let update = json!({ "usbSuspendDisconnectEnabled": enabled });
        self.send_and_save(Command::SetUsbSuspendDisconnectEnabled, enabled, update)?;
        if let Some(status) = &mut self.status {
            status.usb_suspend_disconnect_enabled = enabled;
        }
        Ok(())
    }

    pub fn set_sleep_keybind_enabled(&mut self, enabled: bool) -> Result<()> {
        self.send_and_save(Command::SetSleepKeybindEnabled, enabled, json!({ "sleepKeybindEnabled": enabled }))?;
        if let Some(status) = &mut self.status {
            status.sleep_keybind_enabled = enabled;
        }
        Ok(())
    }

    pub fn set_speaker_volume_shortcut_enabled(&mut self, enabled: bool) -> Result<()> {
        let update = json!({ "speakerVolumeShortcutEnabled": enabled });
        self.send_and_save(Command::SetSpeakerVolumeShortcutEnabled, enabled, update)
    }

    pub fn set_power_saving_enabled(&mut self, enabled: bool) -> Result<()> {
        self.save(json!({ "controllerPowerSavingEnabled": enabled }))?;
        if self.connected() {
            let active = self.power_saving_now();
            if self.power_saving.replace(active) != Some(active) {
                self.apply_power_saving()?;
            }
        }
        Ok(())
    }

    pub fn set_startup_profile(&mut self, id: &str) -> Result<()> {
        let id = if self.is_users_profile(id) { id } else { "" };
        self.save(json!({ "startupControllerProfileId": id }))
    }

    pub fn set_profile_shortcut_enabled(&mut self, enabled: bool) -> Result<()> {
        let update = json!({ "profileShortcutEnabled": enabled });
        self.save_and_send(update, Command::SetProfileShortcutEnabled, |_| enabled.into())
    }

    pub fn set_mute_led_enabled(&mut self, enabled: bool) -> Result<()> {
        self.save_and_send(json!({ "muteLedEnabled": enabled }), Command::SetMuteLedEnabled, |_| enabled.into())
    }

    pub fn set_mic_processing(&mut self, processing: f64) -> Result<()> {
        let update = json!({ "micProcessing": percent(processing, 3) });
        self.save_and_send(update, Command::SetMicProcessing, |settings| settings.mic_processing.into())
    }

    pub fn set_mic_speaker_gain_level(&mut self, level: f64) -> Result<()> {
        let update = json!({ "micSpeakerGainLevel": percent(level, 7) });
        self.save_and_send(update, Command::SetMicSpeakerGain, |settings| settings.mic_speaker_gain_level.into())
    }

    pub fn set_speaker_boost(&mut self, db: f64) -> Result<()> {
        // 0 stands for the default.
        let db = if round(db) == 0.0 { 6.0 } else { round(db).clamp(1.0, 18.0) };
        self.save_and_send(json!({ "speakerBoostDb": db as u8 }), Command::SetSpeakerBoost, |settings| {
            settings.speaker_boost_db.into()
        })
    }

    pub fn set_polling_rate(&mut self, mode: PollingRateMode) -> Result<()> {
        self.send_and_save(Command::SetPollingRateMode, mode as u16, json!({ "pollingRateMode": mode }))
    }

    pub fn set_touchpad_mouse_enabled(&mut self, enabled: bool) -> Result<()> {
        self.send_and_save(Command::SetTouchpadPointer, enabled, json!({ "touchpadMouseEnabled": enabled }))
    }

    pub fn set_notify_low_battery(&mut self, enabled: bool) -> Result<()> {
        self.low_battery_shown = false;
        self.save(json!({ "notifyLowBattery": enabled }))
    }

    pub fn set_battery_warning_enabled(&mut self, enabled: bool) -> Result<()> {
        self.save(json!({ "lightbarBatteryWarningEnabled": enabled }))?;
        match self.status.clone() {
            Some(status) if self.connected() => self.sync_battery_warning(&status),
            _ => Ok(()),
        }
    }

    pub fn sleep_controller(&mut self) -> Result<()> {
        self.send(Command::SleepController, 0u16, Expect::Any)
    }

    /// Gain and controller for a test of the haptics, unless the bridge is
    /// just becoming another controller.
    pub fn haptics_test(&self) -> Option<(u16, HostPersonaMode)> {
        let ready = self.active_transition().is_none();
        ready.then(|| (self.settings().profile.haptics_gain_percent.min(MAX_GAIN), self.persona()))
    }

    pub fn test_classic_rumble(&mut self) -> Result<()> {
        self.send(Command::TestClassicRumble, 0u16, Expect::Any)
    }

    pub fn test_triggers(&mut self, mode: Option<TriggerTestMode>, target: Target) -> Result<()> {
        let mode = mode.unwrap_or(self.settings().profile.trigger_test_mode);
        self.send(Command::TestAdaptiveTriggers, test_value(mode, target), Expect::Any)
    }

    pub fn preview_trigger_effect(&mut self, effect: &Value) -> Result<()> {
        let effect = Preview::deserialize(effect)?;
        let share = |value| percent(value, 100) as u8;
        let payload = [share(effect.start_percent), share(effect.wall_percent), share(effect.force_percent)];
        let value = test_value(effect.mode, effect.target);
        self.send_with(Command::PreviewAdaptiveTriggerEffect, value, &payload, Expect::Any)
    }

    pub fn set_persona(&mut self, persona: HostPersonaMode) -> Result<()> {
        let previous = self.persona();
        let changes = previous != persona;
        let restore_output = changes && self.host.output_is_bridge();
        self.send_and_save(Command::SetHostPersona, persona as u16, json!({ "hostPersonaMode": persona }))?;
        if changes {
            let now = self.host.now();
            let until = now + TRANSITION_TIMEOUT_MS + RECONNECT_GRACE_MS;
            self.output_restore = restore_output
                .then_some(OutputRestore { persona, until: until + OUTPUT_RESTORE_GRACE_MS, next_at: 0 });
            self.transition = Some(ActiveTransition {
                shown: Transition {
                    from: previous,
                    to: persona,
                    started_at: now,
                    deadline_at: now + TRANSITION_TIMEOUT_MS,
                },
                until,
                completed: false,
            });
            self.stop_audio_haptics();
            self.show_transition(now);
        }
        Ok(())
    }

    pub fn restore_defaults(&mut self) -> Result<()> {
        self.send(Command::RestoreDefaults, 0u16, Expect::Changed)?;
        self.store.restore_defaults()?;
        self.update_audio_haptics()
    }

    // Presets and profiles.

    /// Applies the settings after most of them may have changed.
    fn reapply(&mut self) -> Result<()> {
        if self.connected() { self.apply_settings(Expect::Accepted) } else { Ok(()) }
    }

    fn reapply_buttons(&mut self) -> Result<()> {
        if self.connected() { self.apply_button_remap() } else { Ok(()) }
    }

    pub fn apply_preset(&mut self, preset: Preset) -> Result<()> {
        self.store.apply_preset(preset, preset_settings(preset))?;
        self.reapply()
    }

    pub fn select_controller_profile(&mut self, id: &str) -> Result<()> {
        self.store.select_controller_profile(id)?;
        self.reapply()
    }

    pub fn delete_controller_profile(&mut self, id: &str) -> Result<()> {
        self.store.delete_controller_profile(id)?;
        self.reapply()
    }

    pub fn save_controller_profile(&mut self, name: Option<&str>) -> Result<()> {
        self.store.save_controller_profile(name, self.host.now())?;
        Ok(())
    }

    pub fn update_controller_profile(&mut self, id: &str) -> Result<()> {
        self.store.update_controller_profile(id)?;
        Ok(())
    }

    pub fn rename_controller_profile(&mut self, id: &str, name: &str) -> Result<()> {
        self.store.rename_controller_profile(id, name)?;
        Ok(())
    }

    pub fn set_button_remap(&mut self, button: RemapButton, target: RemapButton) -> Result<()> {
        self.store.set_button_remap(button, target)?;
        self.reapply_buttons()
    }

    pub fn select_remapping_profile(&mut self, id: &str) -> Result<()> {
        self.store.select_remapping_profile(id)?;
        self.reapply_buttons()
    }

    pub fn delete_remapping_profile(&mut self, id: &str) -> Result<()> {
        self.store.delete_remapping_profile(id)?;
        self.reapply_buttons()
    }

    pub fn restore_remapping_defaults(&mut self) -> Result<()> {
        self.store.restore_remapping_defaults()?;
        self.reapply_buttons()
    }

    pub fn save_remapping_profile(&mut self, name: Option<&str>) -> Result<()> {
        self.store.save_remapping_profile(name, self.host.now())?;
        Ok(())
    }

    pub fn update_remapping_profile(&mut self, id: &str) -> Result<()> {
        self.store.update_remapping_profile(id)?;
        Ok(())
    }

    pub fn rename_remapping_profile(&mut self, id: &str, name: &str) -> Result<()> {
        self.store.rename_remapping_profile(id, name)?;
        Ok(())
    }

    /// Changes chord functions, assignments or both.
    pub fn set_chords(&mut self, functions: Option<Value>, assignments: Option<Value>) -> Result<()> {
        let mut update = json!({});
        for (key, value) in [("chordFunctions", functions), ("chordAssignments", assignments)] {
            if let Some(value) = value {
                update[key] = value;
            }
        }
        self.save(update)?;
        if self.connected() { self.apply_chords() } else { Ok(()) }
    }

    /// Links a game to one of the user's profiles. `None` removes the link.
    pub fn link_game(&mut self, trigger_profile_id: &str, profile_id: Option<&str>) -> Result<()> {
        let mut links = self.settings().game_profile_links.clone();
        match profile_id.filter(|id| self.is_users_profile(id)) {
            Some(id) => links.insert(trigger_profile_id.into(), id.into()),
            None => links.remove(trigger_profile_id),
        };
        self.save(json!({ "gameProfileLinks": links }))
    }

    pub fn remove_game_settings(&mut self, trigger_profile_id: &str) -> Result<()> {
        let id = game_settings_id(trigger_profile_id);
        self.store.remove_controller_profile(&id)?;
        self.store.remove_remapping_profile(&id)?;
        // If they were selected, others are now.
        self.reapply()?;
        self.reapply_buttons()
    }

    // One step of a chord or shortcut.

    pub(super) fn step_speaker(&mut self, by: i32) -> Result<()> {
        let settings = &self.settings().profile;
        let next = step(settings.speaker_volume_percent, by, 100).filter(|_| settings.speaker_enabled);
        next.map_or(Ok(()), |next| self.set_speaker_volume(next))
    }

    pub(super) fn step_mic(&mut self, by: i32) -> Result<()> {
        let settings = &self.settings().profile;
        let next = step(settings.mic_volume_percent, by, 100).filter(|_| settings.duplex_mic_enabled);
        next.map_or(Ok(()), |next| self.set_mic_volume(next))
    }

    pub(super) fn step_haptics(&mut self, by: i32) -> Result<()> {
        let max = feedback_gain_max(self.settings());
        let settings = &self.settings().profile;
        let next = step(settings.haptics_gain_percent, by, max).filter(|_| settings.haptics_enabled);
        next.map_or(Ok(()), |next| self.set_haptics_gain(next))
    }

    pub(super) fn step_rumble(&mut self, by: i32) -> Result<()> {
        let max = feedback_gain_max(self.settings());
        let settings = &self.settings().profile;
        let next = step(settings.classic_rumble_gain_percent, by, max).filter(|_| settings.classic_rumble_enabled);
        next.map_or(Ok(()), |next| self.set_classic_rumble_gain(next))
    }

    pub(super) fn step_triggers(&mut self, by: i32) -> Result<()> {
        let settings = &self.settings().profile;
        let next = step(settings.trigger_effect_intensity_percent, by, 100);
        let next = next.filter(|_| settings.adaptive_triggers_enabled);
        next.map_or(Ok(()), |next| self.set_trigger_effect_intensity(next))
    }

    pub(super) fn step_brightness(&mut self, by: i32) -> Result<()> {
        let settings = &self.settings().profile;
        let next = step(settings.lightbar_brightness_percent, by, 100).filter(|_| settings.lightbar_enabled);
        let color = settings.lightbar_color.clone();
        next.map_or(Ok(()), |next| self.set_lightbar_color(&color, next))
    }
}
