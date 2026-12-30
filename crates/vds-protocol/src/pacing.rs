// SPDX-License-Identifier: MIT
//! Audio queue depth and controller buffer length control.

/// Drops a queued chunk when a backlog never drains over a ~2 s window, since
/// it would otherwise add its latency for the rest of the stream.
pub struct AudioQueueTrimmer {
    packets: usize,
    min_depth: usize,
}

impl Default for AudioQueueTrimmer {
    fn default() -> Self {
        Self { packets: 0, min_depth: usize::MAX }
    }
}

impl AudioQueueTrimmer {
    pub const WINDOW_PACKETS: usize = 188;
    /// The chunk being sent plus one spare.
    pub const TARGET_MIN_DEPTH: usize = 2;

    /// Call before each send with the depth including the chunk to be sent.
    pub fn should_trim(&mut self, depth: usize, target_min_depth: usize) -> bool {
        self.min_depth = self.min_depth.min(depth);
        self.packets += 1;
        if self.packets < Self::WINDOW_PACKETS {
            return false;
        }
        let trim = self.min_depth > target_min_depth;
        self.reset();
        trim
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Picks the controller's audio buffer (3 kHz samples) from the gaps between
/// Bluetooth sends: it covers the 3rd-longest gap of ~3 s plus headroom.
pub struct HapticsBufferTuner {
    length: u8,
    needed: [u8; Self::WINDOW_PACKETS],
    next: usize,
    filled: usize,
    counts: [u16; 256],
}

impl HapticsBufferTuner {
    pub const MIN_LENGTH: u8 = 40;
    pub const MAX_LENGTH: u8 = 128;
    pub const HEADROOM_US: i64 = 2000;
    pub const WINDOW_PACKETS: usize = 282;
    pub const COVERED_RANK: usize = 3;

    pub fn new(initial: u8) -> Self {
        Self {
            length: initial.clamp(Self::MIN_LENGTH, Self::MAX_LENGTH),
            needed: [0; Self::WINDOW_PACKETS],
            next: 0,
            filled: 0,
            counts: [0; 256],
        }
    }

    pub fn buffer_length(&self) -> u8 {
        self.length
    }

    /// Call after each send with the gap since the previous one.
    pub fn on_send(&mut self, gap_us: i64) -> u8 {
        let samples = ((gap_us + Self::HEADROOM_US) * crate::HAPTICS_SAMPLE_RATE as i64 + 999_999)
            / 1_000_000;
        let needed = samples.clamp(0, 255) as u8;
        if self.filled == Self::WINDOW_PACKETS {
            self.counts[usize::from(self.needed[self.next])] -= 1;
        } else {
            self.filled += 1;
        }
        self.needed[self.next] = needed;
        self.counts[usize::from(needed)] += 1;
        self.next = (self.next + 1) % Self::WINDOW_PACKETS;

        if self.filled >= Self::COVERED_RANK {
            let mut seen = 0;
            for length in (0..self.counts.len()).rev() {
                seen += usize::from(self.counts[length]);
                if seen >= Self::COVERED_RANK {
                    self.length = (length as u8).clamp(Self::MIN_LENGTH, Self::MAX_LENGTH);
                    break;
                }
            }
        }
        self.length
    }
}
