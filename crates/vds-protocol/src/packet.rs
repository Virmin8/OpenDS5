// SPDX-License-Identifier: MIT
//! Bluetooth HID packets: checksums, parsing and the haptics/audio reports.

use crate::*;

const OUTPUT_CRC_SEED: u32 = 0xeada_2d49;
const FEATURE_CRC_SEED: u32 = 0x2060_efc3;
const INPUT_PREFIX: u8 = 0xa1;
const OUTPUT_PREFIX: u8 = 0xa2;
const FEATURE_PREFIX: u8 = 0xa3;
const GET_FEATURE_PREFIX: u8 = 0x43;
const SET_FEATURE_PREFIX: u8 = 0x53;
const INPUT_PAYLOAD: usize = 3;
const INPUT_MIN_SIZE: usize = INPUT_PAYLOAD + USB_INPUT_REPORT_SIZE - 1;
const MIC_OPUS_OFFSET: usize = 4;
const SPEAKER_BLOCK: usize = 142;

pub const BT_STATE_REPORT_ID: u8 = 0x31;
pub const BT_STATE_REPORT_SIZE: usize = 78;
pub const BT_INIT_REPORT_SIZE: usize = 142;
pub const BT_HAPTICS_REPORT_ID: u8 = 0x36;
pub const BT_HAPTICS_REPORT_SIZE: usize = 398;
/// The 0x36 layout without the speaker block: about half the airtime.
pub const BT_HAPTICS_ONLY_REPORT_ID: u8 = 0x33;
pub const BT_HAPTICS_ONLY_REPORT_SIZE: usize = 206;

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut value = i as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(value & 1));
            bit += 1;
        }
        table[i] = value;
        i += 1;
    }
    table
};

fn fill_checksum(report: &mut [u8], seed: u32) {
    let (data, tail) = report
        .split_last_chunk_mut::<4>()
        .expect("report is too small for a CRC");
    let crc = !data.iter().fold(!seed, |crc, byte| {
        (crc >> 8) ^ CRC_TABLE[usize::from(crc as u8 ^ byte)]
    });
    *tail = crc.to_le_bytes();
}

/// Panics when `report` is shorter than the 4-byte checksum.
pub fn fill_output_report_checksum(report: &mut [u8]) {
    fill_checksum(report, OUTPUT_CRC_SEED);
}

/// Panics when `report` is shorter than the 4-byte checksum.
pub fn fill_feature_report_checksum(report: &mut [u8]) {
    fill_checksum(report, FEATURE_CRC_SEED);
}

pub fn hidp_output_packet(report: &[u8]) -> Vec<u8> {
    [&[OUTPUT_PREFIX], report].concat()
}

pub fn feature_get_packet(report_id: u8) -> [u8; 2] {
    [GET_FEATURE_PREFIX, report_id]
}

pub fn feature_set_packet(report: &[u8]) -> Vec<u8> {
    if report.is_empty() {
        return Vec::new();
    }
    let mut packet = [&[SET_FEATURE_PREFIX], report].concat();
    if report.len() >= 4 {
        fill_feature_report_checksum(&mut packet[1..]);
    }
    packet
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtInputPayload {
    Unknown,
    Control,
    Audio,
}

pub fn bt_input_payload_type(packet: &[u8]) -> BtInputPayload {
    match packet {
        [INPUT_PREFIX, BT_STATE_REPORT_ID, header, ..] => match header & 0x0f {
            1 => BtInputPayload::Control,
            2 => BtInputPayload::Audio,
            _ => BtInputPayload::Unknown,
        },
        _ => BtInputPayload::Unknown,
    }
}

pub fn bt_mic_opus_payload(packet: &[u8]) -> Option<&[u8; MIC_OPUS_SIZE]> {
    if bt_input_payload_type(packet) != BtInputPayload::Audio {
        return None;
    }
    packet.get(MIC_OPUS_OFFSET..)?.first_chunk()
}

pub fn bt_input_to_usb_input(packet: &[u8]) -> Option<[u8; USB_INPUT_REPORT_SIZE]> {
    if packet.len() < INPUT_MIN_SIZE || bt_input_payload_type(packet) != BtInputPayload::Control {
        return None;
    }
    let mut report = [0; USB_INPUT_REPORT_SIZE];
    report[0] = 1;
    report[1..].copy_from_slice(&packet[INPUT_PAYLOAD..INPUT_MIN_SIZE]);
    Some(report)
}

pub fn bt_feature_to_usb_feature_reply(packet: &[u8]) -> Option<&[u8]> {
    match packet {
        [FEATURE_PREFIX, reply @ ..] if !reply.is_empty() => Some(reply),
        _ => None,
    }
}

/// Builds the periodic haptics/speaker reports.
pub struct HapticsPacketBuilder {
    report_sequence: u8,
    packet_sequence: u8,
    buffer_length: u8,
}

impl Default for HapticsPacketBuilder {
    fn default() -> Self {
        Self { report_sequence: 0, packet_sequence: 0, buffer_length: 64 }
    }
}

impl HapticsPacketBuilder {
    /// Lower cuts latency, higher rides out Bluetooth jitter.
    pub fn set_buffer_length(&mut self, length: u8) {
        self.buffer_length = length;
    }

    pub fn build_packet(
        &mut self,
        haptics: &HapticsChunk,
        speaker: &SpeakerChunk,
        state: &DsState,
        audio_sections: bool,
        headset: bool,
    ) -> [u8; BT_HAPTICS_REPORT_SIZE] {
        let mut packet = [0; BT_HAPTICS_REPORT_SIZE];
        self.write_blocks(&mut packet, BT_HAPTICS_REPORT_ID, haptics, state, audio_sections, headset);
        packet[SPEAKER_BLOCK] = if headset { 0x16 } else { 0x13 } | 0x80;
        packet[SPEAKER_BLOCK + 1] = SPEAKER_OPUS_SIZE as u8;
        packet[SPEAKER_BLOCK + 2..][..SPEAKER_OPUS_SIZE].copy_from_slice(speaker);
        fill_output_report_checksum(&mut packet);
        packet
    }

    /// Same haptics and state, no speaker audio.
    pub fn build_haptics_only_packet(
        &mut self,
        haptics: &HapticsChunk,
        state: &DsState,
        audio_sections: bool,
        headset: bool,
    ) -> [u8; BT_HAPTICS_ONLY_REPORT_SIZE] {
        let mut packet = [0; BT_HAPTICS_ONLY_REPORT_SIZE];
        self.write_blocks(
            &mut packet, BT_HAPTICS_ONLY_REPORT_ID, haptics, state, audio_sections, headset,
        );
        fill_output_report_checksum(&mut packet);
        packet
    }

    fn write_blocks(
        &mut self,
        packet: &mut [u8],
        report_id: u8,
        haptics: &HapticsChunk,
        state: &DsState,
        audio_sections: bool,
        headset: bool,
    ) {
        packet[0] = report_id;
        packet[1] = self.report_sequence << 4;
        self.report_sequence = (self.report_sequence + 1) & 0x0f;
        packet[2] = 0x11 | 0x80;
        packet[3] = 7;
        packet[4] = if audio_sections { 0xff } else { 0xfe };
        packet[5..10].fill(self.buffer_length);
        packet[10] = self.packet_sequence;
        self.packet_sequence = self.packet_sequence.wrapping_add(1);
        packet[11] = 0x10 | 0x80;
        packet[12] = DS_STATE_SIZE as u8;

        let s: &mut DsState = (&mut packet[13..13 + DS_STATE_SIZE]).try_into().unwrap();
        *s = *state;
        s[off::FLAG0] &= !off::F0_MIC_VOLUME;
        // Leave power-save (including mic mute) untouched: writing it here
        // would unmute the mic on every audio packet.
        s[off::FLAG1] &= !(off::F1_MUTE_LED | off::F1_POWER_SAVE);
        s[off::POWER_SAVE] = 0;
        s[off::MIC_VOLUME] = 0;
        s[off::MUTE_LED] = 0;
        // Only default the speaker volume to max when nothing has set it.
        if s[off::FLAG0] & off::F0_SPEAKER_VOLUME == 0 {
            s[off::SPEAKER_VOLUME] = off::SPEAKER_VOLUME_MAX;
        }
        s[off::FLAG0] |= off::F0_AUDIO_CONTROL | off::F0_SPEAKER_VOLUME;
        s[off::FLAG1] |= off::F1_AUDIO_CONTROL2;
        s[off::HEADPHONE_VOLUME] = 0x7f;
        let path = if headset { off::PATH_HEADPHONES } else { off::PATH_SPEAKER };
        s[off::AUDIO_CONTROL] = if audio_sections {
            off::with_output_path(s[off::AUDIO_CONTROL], path)
        } else {
            path
        };

        packet[76] = 0x12 | 0x80;
        packet[77] = HAPTICS_SAMPLE_SIZE as u8;
        for (byte, sample) in packet[78..].iter_mut().zip(haptics) {
            *byte = *sample as u8;
        }
    }
}
