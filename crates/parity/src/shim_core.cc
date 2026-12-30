// SPDX-License-Identifier: AGPL-3.0-only
// Flat C interface over the original persona, companion and control code.
#include <cstring>
#include "vds_companion.hh"
#include "vds_config.hh"
#include "vds_log.hh"
#include "vds_persona.hh"
#include "vdsd_common.hh"
using namespace vds;
using u8 = std::uint8_t;
extern "C" { std::int64_t cpp_now_ns = 1'000'000'000'000; }

#include "core.hh"
static std::size_t text(const std::string &s, u8 *out, std::size_t cap) {
  if (s.size() > cap) std::abort();
  std::memcpy(out, s.data(), s.size());
  return s.size();
}

extern "C" {
void cpp_set_time(std::int64_t ns) { cpp_now_ns = ns; }
Core *cpp_core_new(const char *db, const char *log) {
  return new Core{.runtime = {}, .input = {}, .logger = Logger(log), .db = db, .log = log};
}
void cpp_core_free(Core *c) { delete c; }
// status: connected, battery, rssi valid, rssi
std::size_t cpp_core_request(Core *c, const char *p, std::size_t n, const u8 *status, unsigned ports, u8 *out, std::size_t cap) {
  const VdsdControlControllerStatus controllers[] = {
      {.address = "aa:bb:cc:dd:ee:01", .connected = false},
      {.address = "aa:bb:cc:dd:ee:02", .connected = status[0] != 0, .path = "/dev/vds1",
       .battery_status = status[1], .rssi_valid = status[2] != 0, .rssi = static_cast<std::int8_t>(status[3])}};
  std::vector<VdsdControlPortStatus> list;
  for (unsigned i = 0; i < ports; ++i) list.push_back({.port = i, .path = port_path_for_index(i)});
  const std::string request(p, n);
  std::vector<JsonlField> fields;
  const auto name = parse_control_command_name(request, fields);
  if (name == "log") return text(handle_daemon_log_request(fields, c->log, c->trace, c->logger), out, cap);
  return text(handle_vdsd_control_command(request, c->db, controllers, list, [] {
    return std::vector<ControllerTarget>{
        {.address = "aa:bb:cc:dd:ee:03", .name = "Pad \"3\"", .online = true},
        {.address = "aa:bb:cc:dd:ee:01", .name = "Pad\t1", .online = false},
        {.address = "aa:bb:cc:dd:ee:02", .name = "Pad é2", .online = true}};
  }, c->trace, c->reload, c->runtime, c->logger), out, cap);
}
bool cpp_core_take_reload(Core *c) { return std::exchange(c->reload, false); }
void cpp_core_translate(Core *c, u8 *p, std::size_t n) { companion_translate_input(c->runtime, c->input, {p, n}); }
bool cpp_core_expire(Core *c) { return expire_companion_actuation(c->runtime, std::chrono::steady_clock::now()); }
std::int64_t cpp_core_deadline(Core *c) {
  const auto d = next_companion_actuation_deadline(c->runtime);
  return d ? d->time_since_epoch().count() : -1;
}
void cpp_core_audio_status(Core *c, u8 flags, const std::uint32_t *w, const std::uint16_t *h) {
  auto &a = c->runtime.audio_status;
  a.controller_ready = flags & 1; a.duplex_active = flags & 2; a.mic_streaming = flags & 4;
  a.headset_plugged = flags & 8; a.headset_route = flags & 16;
  a.mic_packets_received = w[0]; a.mic_packets_dropped = w[1]; a.mic_decode_success = w[2];
  a.mic_decode_fail = w[3]; a.mic_write_success = w[4]; a.mic_write_short = w[5];
  a.mic_last_decoded_samples = h[0]; a.mic_last_written_bytes = h[1]; a.mic_peak_permille = h[2];
}
// Everything commands can change, as numbers in a fixed order.
std::size_t cpp_core_dump(Core *c, u8 *out, std::size_t cap) {
  const auto &s = c->runtime.settings; const auto &a = c->runtime.actuation;
  std::string t;
  const auto add = [&](auto v) { t += std::to_string(static_cast<long long>(v)) + ' '; };
  const auto effect = [&](const CompanionTriggerEffect &e) {
    if (!e.active) { t += "- "; return; }
    for (const int v : {e.mode, e.target, e.start_percent, e.wall_percent, e.force_percent, e.frequency_hz, e.end_percent, e.end_force_percent}) add(v);
    for (const auto z : e.zone_percents) add(z);
  };
  add(s.haptics_gain_percent); add(s.classic_rumble_gain_percent); add(s.classic_rumble_v1);
  add(s.haptics_buffer_length); add(s.haptics_buffer_auto); add(s.trigger_effect_intensity_percent);
  add(s.player_led_enabled); add(s.led_enabled); add(s.idle_disconnect_enabled); add(s.idle_disconnect_timeout_minutes);
  add(s.speaker_volume_percent); add(s.speaker_gain_level); add(s.speaker_boost_db);
  add(s.lightbar_red); add(s.lightbar_green); add(s.lightbar_blue); add(s.lightbar_brightness_percent);
  add(s.lightbar_override_enabled); add(s.mic_muted); add(s.duplex_enabled); add(s.mic_volume_percent);
  add(s.mute_led_enabled); add(s.mic_processing); add(s.mic_speaker_gain_level); add(s.mute_button_mode);
  add(s.mute_keyboard_usage); add(s.mute_keyboard_modifiers); add(s.usb_suspend_disconnect_enabled);
  add(s.sleep_keybind_enabled); add(s.speaker_volume_shortcut_enabled); add(s.profile_shortcut_enabled);
  add(s.host_persona_mode); add(s.touchpad_pointer_enabled);
  add(a.version); effect(a.persistent_trigger_left); effect(a.persistent_trigger_right); effect(a.test_trigger);
  add(a.test_rumble_active); add(a.test_rumble_active ? a.test_rumble_power : 0); add(a.power_off_pending);
  add(c->trace);
  return text(t, out, cap);
}
bool cpp_input_active(const u8 *p, std::size_t n) { return controller_input_active({p, n}); }

PersonaState *cpp_persona_new() { return new PersonaState; }
void cpp_persona_free(PersonaState *s) { delete s; }
std::size_t cpp_persona_input(PersonaState *s, u8 persona, const u8 *p, std::size_t n, u8 *out) {
  const auto v = persona_input_report(static_cast<HostPersona>(persona), {p, n}, *s);
  std::memcpy(out, v.data(), v.size()); return v.size();
}
bool cpp_persona_output(PersonaState *s, u8 persona, const u8 *p, std::size_t n, u8 *out) {
  const auto v = persona_output_to_ds5(static_cast<HostPersona>(persona), {p, n}, *s);
  if (v) std::memcpy(out, v->data(), v->size());
  return v.has_value();
}
std::size_t cpp_ds4_feature(u8 id, std::size_t want, const u8 *c, std::size_t cn, const u8 *p, std::size_t pn, u8 *out) {
  const auto v = ds4_feature_report(id, want, {c, cn}, {p, pn});
  std::memcpy(out, v.data(), v.size()); return v.size();
}
}
