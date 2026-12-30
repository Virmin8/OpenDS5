// SPDX-License-Identifier: AGPL-3.0-only
//! Test-only bindings to the original C++ (see shim.cc).
use std::ffi::{c_char, c_int, c_long, c_void};

pub type Ptr = *mut c_void;

unsafe extern "C" {
    pub fn cpp_ctl(args: *const u8, n: usize, out: *mut u8, cap: usize) -> usize;
    pub fn cpp_ctl_usage(out: *mut u8, cap: usize) -> usize;
    pub fn cpp_modalias(text: *const u8, n: usize) -> c_int;
    pub fn cpp_state_new() -> Ptr;
    pub fn cpp_state_free(s: Ptr);
    pub fn cpp_state_get(s: Ptr, out: *mut u8);
    pub fn cpp_state_apply(s: Ptr, p: *const u8, n: usize) -> bool;
    pub fn cpp_state_stream(s: Ptr, active: bool, headset: bool);
    pub fn cpp_state_headset(s: Ptr, plugged: bool);
    pub fn cpp_state_led(s: Ptr, on: bool);
    pub fn cpp_state_save(s: Ptr);
    pub fn cpp_state_restore(s: Ptr);
    pub fn cpp_state_report(s: Ptr, out: *mut u8);
    pub fn cpp_state_init(s: Ptr, out: *mut u8);
    pub fn cpp_state_mic(s: Ptr, active: bool, buffer: u8, out: *mut u8);
    pub fn cpp_state_mic_state(s: Ptr, active: bool, muted: bool, out: *mut u8);
    pub fn cpp_state_overrides(s: Ptr, bytes: *const u8, words: *const u16);
    pub fn cpp_after_audio(prev: *const u8, state: *const u8, out: *mut u8);
    pub fn cpp_builder_new() -> Ptr;
    pub fn cpp_builder_free(b: Ptr);
    pub fn cpp_builder_buffer(b: Ptr, n: u8);
    pub fn cpp_builder_full(b: Ptr, h: *const i8, sp: *const u8, st: *const u8, a: bool, hs: bool, out: *mut u8);
    pub fn cpp_builder_only(b: Ptr, h: *const i8, st: *const u8, a: bool, hs: bool, out: *mut u8);
    pub fn cpp_trigger_encode(p: *const u8, out: *mut u8);
    pub fn cpp_trigger_scale(t: *mut u8, percent: u16);
    pub fn cpp_audio_new(frames: usize) -> Ptr;
    pub fn cpp_audio_free(a: Ptr);
    pub fn cpp_audio_set(a: Ptr, boost: f32, volume: u16, haptics: u16, mono: bool);
    pub fn cpp_audio_push(a: Ptr, p: *const u8, n: usize, out: *mut u8, cap: usize) -> usize;
    pub fn cpp_audio_stats(a: Ptr, sum: *mut f64, frames: *mut u64, max: *mut f32);
    pub fn cpp_mic_scale(p: *mut u8, n: usize, volume: u16, muted: bool) -> u16;
    pub fn cpp_mic_new() -> Ptr;
    pub fn cpp_mic_free(d: Ptr);
    pub fn cpp_mic_decode(d: Ptr, p: *const u8, out: *mut u8) -> c_long;
    pub fn cpp_tuner_new(n: u8) -> Ptr;
    pub fn cpp_tuner_free(t: Ptr);
    pub fn cpp_tuner_send(t: Ptr, gap: i64) -> u8;
    pub fn cpp_trim_new() -> Ptr;
    pub fn cpp_trim_free(t: Ptr);
    pub fn cpp_trim(t: Ptr, depth: usize, target: usize) -> bool;
    pub fn cpp_payload_type(p: *const u8, n: usize) -> c_int;
    pub fn cpp_input(p: *const u8, n: usize, out: *mut u8) -> bool;
    pub fn cpp_set_time(ns: i64);
    pub fn cpp_core_new(db: *const c_char, log: *const c_char) -> Ptr;
    pub fn cpp_core_free(c: Ptr);
    pub fn cpp_core_request(c: Ptr, p: *const u8, n: usize, status: *const u8, ports: u32, out: *mut u8, cap: usize) -> usize;
    pub fn cpp_core_take_reload(c: Ptr) -> bool;
    pub fn cpp_core_translate(c: Ptr, p: *mut u8, n: usize);
    pub fn cpp_core_expire(c: Ptr) -> bool;
    pub fn cpp_core_deadline(c: Ptr) -> i64;
    pub fn cpp_core_audio_status(c: Ptr, flags: u8, words: *const u32, halves: *const u16);
    pub fn cpp_core_dump(c: Ptr, out: *mut u8, cap: usize) -> usize;
    pub fn cpp_input_active(p: *const u8, n: usize) -> bool;
    pub fn cpp_persona_new() -> Ptr;
    pub fn cpp_persona_free(s: Ptr);
    pub fn cpp_persona_input(s: Ptr, persona: u8, p: *const u8, n: usize, out: *mut u8) -> usize;
    pub fn cpp_persona_output(s: Ptr, persona: u8, p: *const u8, n: usize, out: *mut u8) -> bool;
    pub fn cpp_ds4_feature(id: u8, want: usize, c: *const u8, cn: usize, p: *const u8, pn: usize, out: *mut u8) -> usize;
    pub fn cpp_bridge_new(core: Ptr, seed: u64, busy: u32, slow: u32) -> Ptr;
    pub fn cpp_bridge_free(b: Ptr);
    pub fn cpp_bridge_call(b: Ptr, op: u32, arg: u32, p: *const u8, n: usize, connected: bool) -> bool;
    pub fn cpp_bridge_take(b: Ptr, out: *mut u8, cap: usize) -> usize;
    pub fn cpp_bridge_wakeup(b: Ptr) -> i64;
    pub fn cpp_bridge_mic_forced(on: bool);
    pub fn cpp_now() -> i64;
    pub fn cpp_core_trace(c: Ptr, flags: u32);
    pub fn cpp_usb_new(profile: u32) -> Ptr;
    pub fn cpp_usb_free(d: Ptr);
    pub fn cpp_usb_request(d: Ptr, p: *const u8, n: usize);
    pub fn cpp_usb_frame(d: Ptr, kind: u16, p: *const u8, n: usize);
    pub fn cpp_usb_reset(d: Ptr);
    pub fn cpp_usb_next(d: Ptr) -> i64;
    pub fn cpp_usb_take(d: Ptr, out: *mut u8, cap: usize) -> usize;
    pub fn cpp_feature_set(p: *const u8, n: usize, out: *mut u8) -> usize;
}

/// xorshift64*: reproducible input for both sides.
pub struct Rng(pub u64);

impl Rng {
    pub fn draw(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        (self.draw() >> 32) % n
    }
    pub fn flag(&mut self) -> bool {
        self.below(2) == 1
    }
    pub fn byte(&mut self) -> u8 {
        (self.draw() >> 56) as u8
    }
    pub fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len() as u64) as usize]
    }
    pub fn bytes<const N: usize>(&mut self) -> [u8; N] {
        std::array::from_fn(|_| self.byte())
    }
}
