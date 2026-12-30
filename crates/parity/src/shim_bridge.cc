// SPDX-License-Identifier: AGPL-3.0-only
// The original bridge behind a simulated link; tests/bridge.rs has its twin.
#include <cstring>
#include "core.hh"
#include "vds_bridge.hh"
using u8 = std::uint8_t;

namespace {
struct Io final : BridgeBluetooth, BridgeUsb {
  std::uint64_t seed;
  std::uint32_t busy, slow;
  std::vector<u8> events;

  std::uint32_t roll() {
    seed = seed * 6364136223846793005ull + 1442695040888963407ull;
    return static_cast<std::uint32_t>((seed >> 33) % 100);
  }
  void event(u8 tag, std::span<const u8> bytes) {
    events.push_back(tag);
    events.push_back(static_cast<u8>(bytes.size()));
    events.push_back(static_cast<u8>(bytes.size() >> 8));
    events.insert(events.end(), bytes.begin(), bytes.end());
  }
  bool attempt() {
    if (roll() < slow) cpp_now_ns += roll() * 333'000;
    return roll() >= busy;
  }
  bool try_send_output_report(std::span<const u8> report) override {
    const bool sent = attempt();
    event(sent ? 1 : 2, report);
    return sent;
  }
  std::optional<std::vector<u8>> get_feature_report(u8 id) override {
    event(3, std::span(&id, 1));
    if (roll() < 50) return std::nullopt;
    std::vector<u8> reply(1 + roll() % 63);
    for (auto &byte : reply) byte = static_cast<u8>(roll());
    if (roll() < 90) reply[0] = id;
    return reply;
  }
  void set_feature_report(std::span<const u8> report) override { event(4, report); }
  bool write_frame(std::uint32_t type, std::span<const u8> payload) override {
    const bool sent = attempt();
    event(static_cast<u8>(16 + type * 2 + (sent ? 0 : 1)), payload);
    return sent;
  }
};
struct Bridge { Core *core; Io io; BridgePort port; };
}

extern "C" {
std::int64_t cpp_now() { return cpp_now_ns; }
void cpp_core_trace(Core *c, std::uint32_t flags) { c->trace = flags; }
void cpp_bridge_mic_forced(bool on) { bridge_settings().mic_forced = on; }
Bridge *cpp_bridge_new(Core *core, std::uint64_t seed, std::uint32_t busy, std::uint32_t slow) {
  bridge_settings() = {};
  auto *b = new Bridge{.core = core, .io = {}, .port = {}};
  b->io.seed = seed; b->io.busy = busy; b->io.slow = slow;
  b->port.path = "/dev/vds0";
  return b;
}
void cpp_bridge_free(Bridge *b) { delete b; }
bool cpp_bridge_call(Bridge *b, std::uint32_t op, std::uint32_t arg, const u8 *p, std::size_t n, bool connected) {
  auto &port = b->port; auto &io = b->io; auto &log = b->core->logger;
  const auto trace = b->core->trace;
  const std::span<const u8> data(p, n);
  const auto now = std::chrono::steady_clock::now();
  switch (op) {
  case 0: bridge_handle_usb_frame(port, arg, data, connected ? &io : nullptr, io, trace, log); return true;
  case 1: return bridge_handle_bt_input(port, data, now, io, io, b->core->runtime, trace, log).idle_timeout;
  case 2: return bridge_flush_audio(port, io, trace, log);
  case 3: bridge_enqueue_waveout(port, trace, log); return true;
  case 4: bridge_retry_mic_open(port, io, log); return true;
  case 5: return bridge_flush_pending_state(port, io, trace, log);
  case 6: {
    const auto overrides = bridge_companion_overrides(b->core->runtime);
    bridge_apply_companion(port, b->core->runtime.settings, overrides, io, trace, log);
    return true;
  }
  case 7: bridge_handle_feature_reply(port, data, io, trace, log); return true;
  case 8: bridge_store_feature_report(port, data); return true;
  case 9: bridge_cache_feature_report(port, data, io, arg != 0, log); return true;
  case 10: bridge_reset(port); return true;
  case 11: bridge_on_disconnect(port); return true;
  case 12: port.persona = static_cast<HostPersona>(arg); port.persona_state = {}; return true;
  case 13: port.audio_prime_chunks = arg; return true;
  case 14: {
    const auto json = bridge_audio_stats_json(port, now);
    io.event(5, {reinterpret_cast<const u8 *>(json.data()), json.size()});
    return true;
  }
  case 15: b->core->runtime.audio_status = bridge_audio_status(port); return true;
  case 16: {
    const u8 battery = port.battery_status;
    io.event(6, {&battery, 1});
    const auto &s = bridge_settings();
    const u8 flags[] = {static_cast<u8>(s.host_persona), static_cast<u8>(s.speaker_boost_db), s.mic_allowed, s.mic_muted, s.mute_led_enabled, static_cast<u8>(s.mic_volume_percent)};
    io.event(7, flags);
    return true;
  }
  }
  std::abort();
}
std::size_t cpp_bridge_take(Bridge *b, u8 *out, std::size_t cap) {
  auto &events = b->io.events;
  if (events.size() > cap) std::abort();
  const auto size = events.size();
  if (size) std::memcpy(out, events.data(), size);
  events.clear();
  return size;
}
// Nanoseconds until the next wakeup, -1 for none.
std::int64_t cpp_bridge_wakeup(Bridge *b) {
  const auto now = std::chrono::steady_clock::now();
  const auto wake = bridge_next_wakeup(b->port, now);
  return wake ? std::max<std::int64_t>((*wake - now).count(), 0) : -1;
}
}
