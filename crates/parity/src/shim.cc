// SPDX-License-Identifier: AGPL-3.0-only
// Flat C interface over the original C++ classes.
#include <cstring>
#include "vds_companion.hh"
#include "vds_protocol.hh"
using namespace vds;
using u8 = std::uint8_t;
using u16 = std::uint16_t;
template <class A> static void put(u8 *out, const A &a) { std::memcpy(out, a.data(), a.size()); }
template <std::size_t N> static auto fixed(const u8 *p) { return std::span<const u8, N>(p, N); }
static auto hap(const std::int8_t *p) { return std::span<const std::int8_t, kHapticsSampleSize>(p, kHapticsSampleSize); }

struct State { DsOutputState s; DsOutputState::HostState saved; };

extern "C" {
State *cpp_state_new() { auto *s = new State; s->saved = s->s.host_state(); return s; }
void cpp_state_free(State *s) { delete s; }
void cpp_state_get(State *s, u8 *out) { put(out, s->s.state()); }
bool cpp_state_apply(State *s, const u8 *p, std::size_t n) { return s->s.apply_usb_output_report({p, n}); }
void cpp_state_stream(State *s, bool a, bool h) { s->s.set_audio_out_stream_active(a, h); }
void cpp_state_headset(State *s, bool p) { s->s.set_headset_mic_plugged(p); }
void cpp_state_led(State *s, bool on) { s->s.set_mic_mute_led(on); }
void cpp_state_save(State *s) { s->saved = s->s.host_state(); }
void cpp_state_restore(State *s) { s->s.restore_host_state(s->saved); }
void cpp_state_report(State *s, u8 *out) { put(out, s->s.build_bt_state_report()); }
void cpp_state_init(State *s, u8 *out) { put(out, s->s.build_bt_init_report()); }
void cpp_state_mic(State *s, bool a, u8 b, u8 *out) { put(out, s->s.build_bt_mic_report(a, b)); }
void cpp_state_mic_state(State *s, bool a, bool m, u8 *out) { put(out, s->s.build_bt_mic_state_report(a, m)); }
// b: override, enabled, r, g, b, brightness, player, v1, right on, left on,
//    test on, test power, gain, mic processing, mic gain; then right, left.
void cpp_state_overrides(State *s, const u8 *b, const u16 *w) {
  DsCompanionOverrides o;
  o.lightbar_override = b[0]; o.lightbar_enabled = b[1];
  o.lightbar_color = {b[2], b[3], b[4]};
  o.lightbar_brightness_percent = b[5]; o.player_led_enabled = b[6];
  o.classic_rumble_v1 = b[7]; o.right_trigger_active = b[8]; o.left_trigger_active = b[9];
  o.test_rumble_active = b[10]; o.test_rumble_power = b[11];
  o.speaker_gain_level = b[12]; o.mic_processing = b[13]; o.mic_speaker_gain_level = b[14];
  std::memcpy(o.right_trigger.data(), b + 15, 11);
  std::memcpy(o.left_trigger.data(), b + 26, 11);
  o.classic_rumble_gain_percent = w[0]; o.trigger_intensity_percent = w[1];
  o.speaker_volume_percent = w[2];
  s->s.set_companion_overrides(o);
}
void cpp_after_audio(const u8 *prev, const u8 *state, u8 *out) {
  DsState p, s; std::memcpy(p.data(), prev, 63); std::memcpy(s.data(), state, 63);
  put(out, state_after_audio_packet(p, s));
}

HapticsPacketBuilder *cpp_builder_new() { return new HapticsPacketBuilder; }
void cpp_builder_free(HapticsPacketBuilder *b) { delete b; }
void cpp_builder_buffer(HapticsPacketBuilder *b, u8 n) { b->set_buffer_length(n); }
void cpp_builder_full(HapticsPacketBuilder *b, const std::int8_t *h, const u8 *sp, const u8 *st, bool a, bool hs, u8 *out) {
  put(out, b->build_packet(hap(h), fixed<kSpeakerOpusSize>(sp), fixed<kDsStateSize>(st), a, hs));
}
void cpp_builder_only(HapticsPacketBuilder *b, const std::int8_t *h, const u8 *st, bool a, bool hs, u8 *out) {
  put(out, b->build_haptics_only_packet(hap(h), fixed<kDsStateSize>(st), a, hs));
}

// p: mode, start, wall, force, hz, end, end force, zones[10]
void cpp_trigger_encode(const u8 *p, u8 *out) {
  CompanionTriggerEffect e; e.active = true;
  e.mode = p[0]; e.start_percent = p[1]; e.wall_percent = p[2]; e.force_percent = p[3];
  e.frequency_hz = p[4]; e.end_percent = p[5]; e.end_force_percent = p[6];
  std::memcpy(e.zone_percents.data(), p + 7, 10);
  encode_companion_trigger_effect_v2(std::span<u8, 11>(out, 11), e);
}
void cpp_trigger_scale(u8 *t, u16 percent) { scale_trigger_effect(std::span<u8, 11>(t, 11), percent); }

PcmAudioExtractor *cpp_audio_new(std::size_t frames) { return new PcmAudioExtractor(frames); }
void cpp_audio_free(PcmAudioExtractor *a) { delete a; }
void cpp_audio_set(PcmAudioExtractor *a, float boost, u16 volume, u16 haptics, bool mono) {
  a->set_speaker_boost_db(boost); a->set_speaker_volume_percent(volume);
  a->set_haptics_gain_percent(haptics); a->set_speaker_mono(mono);
}
// Each chunk: haptics[64], speaker[200], three signal flags.
std::size_t cpp_audio_push(PcmAudioExtractor *a, const u8 *p, std::size_t n, u8 *out, std::size_t cap) {
  const auto chunks = a->push_usb_audio({p, n});
  if (chunks.size() > cap) return SIZE_MAX;
  for (const auto &c : chunks) {
    std::memcpy(out, c.haptics.data(), 64); std::memcpy(out + 64, c.speaker.data(), 200);
    out[264] = c.has_signal; out[265] = c.has_haptics_signal; out[266] = c.has_speaker_signal;
    out += 267;
  }
  return chunks.size();
}
void cpp_audio_stats(PcmAudioExtractor *a, double *sum, std::uint64_t *frames, float *max) {
  const auto s = a->take_speaker_limiter_stats();
  *sum = s.reduction_db_sum; *frames = s.frames; *max = s.max_reduction_db;
}
u16 cpp_mic_scale(u8 *p, std::size_t n, u16 v, bool m) { return scale_mic_pcm({p, n}, v, m); }

MicAudioDecoder *cpp_mic_new() { return new MicAudioDecoder; }
void cpp_mic_free(MicAudioDecoder *d) { delete d; }
long cpp_mic_decode(MicAudioDecoder *d, const u8 *p, u8 *out) {
  try { const auto v = d->decode(fixed<kMicOpusSize>(p)); put(out, v); return static_cast<long>(v.size()); }
  catch (const std::exception &) { return -1; }
}

HapticsBufferTuner *cpp_tuner_new(u8 n) { return new HapticsBufferTuner(n); }
void cpp_tuner_free(HapticsBufferTuner *t) { delete t; }
u8 cpp_tuner_send(HapticsBufferTuner *t, std::int64_t gap) { return t->on_send(gap); }
AudioQueueTrimmer *cpp_trim_new() { return new AudioQueueTrimmer; }
void cpp_trim_free(AudioQueueTrimmer *t) { delete t; }
bool cpp_trim(AudioQueueTrimmer *t, std::size_t d, std::size_t target) { return t->should_trim(d, target); }

int cpp_payload_type(const u8 *p, std::size_t n) { return static_cast<int>(bt_input_payload_type({p, n})); }
bool cpp_input(const u8 *p, std::size_t n, u8 *out) {
  const auto r = bt_input_to_usb_input({p, n}); if (r) put(out, *r); return r.has_value();
}
std::size_t cpp_feature_set(const u8 *p, std::size_t n, u8 *out) {
  const auto v = feature_set_packet({p, n}); if (!v.empty()) put(out, v); return v.size();
}
}
