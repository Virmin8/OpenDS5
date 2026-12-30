// SPDX-License-Identifier: AGPL-3.0-only
//! What the interface sees of the bridge.

use crate::protocol::{AudioDebugStats, AudioStatus, BridgeAck, BridgeStatus, HostPersonaMode};
use crate::settings::Settings;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// Neither vdsd nor a Pico answers.
    #[default]
    NoBridge,
    /// A controller without the bridge's firmware.
    NormalFirmware,
    Connected,
    Incompatible,
    Transitioning,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HidDevice {
    pub path: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub product: String,
    pub manufacturer: String,
    pub interface: i32,
}

impl HidDevice {
    pub(super) fn is_dualsense(&self) -> bool {
        self.vendor_id == 0x054c
            && matches!(self.product_id, 0x0ce6 | 0x0df2)
            && self.product.to_ascii_lowercase().contains("dualsense")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareUpdate {
    pub current_version: String,
    pub available_version: &'static str,
}

/// The bridge becoming another kind of controller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transition {
    pub from: HostPersonaMode,
    pub to: HostPersonaMode,
    pub started_at: u64,
    pub deadline_at: u64,
}

/// Logs from a Pico with debug firmware.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Traces {
    pub audio_debug_log_path: Option<String>,
    pub audio_debug_log_lines: Vec<String>,
    pub audio_debug_dropped_count: u16,
    pub audio_debug_stats: Option<AudioDebugStats>,
    pub trigger_trace_lines: Vec<String>,
    pub trigger_trace_dropped_count: u16,
    pub feedback_trace_lines: Vec<String>,
    pub feedback_trace_dropped_count: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostics {
    pub hid_path: Option<String>,
    pub protocol_version: Option<String>,
    pub uptime_seconds: Option<u32>,
    pub settings_revision: Option<u16>,
    pub last_ack: Option<BridgeAck>,
    pub last_error: Option<String>,
    pub firmware_update_available: Option<FirmwareUpdate>,
    pub last_poll_at: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Snapshot<'a> {
    pub state: State,
    pub message: &'a str,
    pub status: &'a Option<BridgeStatus>,
    pub settings: Settings,
    pub diagnostics: FullDiagnostics<'a>,
    pub persona_transition: Option<Transition>,
    pub battery_minutes_left: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FullDiagnostics<'a> {
    #[serde(flatten)]
    pub basic: &'a Diagnostics,
    pub raw_devices: &'a [HidDevice],
    #[serde(flatten)]
    pub traces: &'a Traces,
    pub audio_status: &'a Option<AudioStatus>,
}

/// The snapshot without what changes all the time, to tell whether the
/// interface needs a new one.
pub(super) fn essence(mut snapshot: Value) -> Value {
    if let Some(Value::Object(status)) = snapshot.get_mut("status") {
        status.remove("uptimeSeconds");
    }
    if let Some(Value::Object(diagnostics)) = snapshot.get_mut("diagnostics") {
        for key in ["uptimeSeconds", "lastPollAt", "rawDevices", "audioDebugStats"] {
            diagnostics.remove(key);
        }
    }
    snapshot
}
