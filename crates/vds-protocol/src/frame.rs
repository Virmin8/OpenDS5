// SPDX-License-Identifier: MIT
//! Internal frame format between the USB and Bluetooth sides.

pub const MAX_PAYLOAD: usize = 4096;
pub const HEADER_SIZE: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum FrameType {
    Status = 0,
    UsbHidOut = 1,
    UsbFeatureGet = 2,
    UsbFeatureSet = 3,
    UsbAudioOut = 4,
    UsbHidIn = 5,
    UsbFeatureReply = 6,
    UsbInterface = 7,
    BtControlPacket = 8,
    BtInterruptPacket = 9,
    UsbAudioIn = 10,
}

impl FrameType {
    pub fn from_value(value: u16) -> Option<Self> {
        const ALL: [FrameType; 11] = [
            FrameType::Status, FrameType::UsbHidOut, FrameType::UsbFeatureGet,
            FrameType::UsbFeatureSet, FrameType::UsbAudioOut, FrameType::UsbHidIn,
            FrameType::UsbFeatureReply, FrameType::UsbInterface, FrameType::BtControlPacket,
            FrameType::BtInterruptPacket, FrameType::UsbAudioIn,
        ];
        ALL.get(usize::from(value)).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Status => "STATUS",
            Self::UsbHidOut => "USB_HID_OUT",
            Self::UsbFeatureGet => "USB_FEATURE_GET",
            Self::UsbFeatureSet => "USB_FEATURE_SET",
            Self::UsbAudioOut => "USB_AUDIO_OUT",
            Self::UsbHidIn => "USB_HID_IN",
            Self::UsbFeatureReply => "USB_FEATURE_REPLY",
            Self::UsbInterface => "USB_INTERFACE",
            Self::BtControlPacket => "BT_CONTROL_PACKET",
            Self::BtInterruptPacket => "BT_INTERRUPT_PACKET",
            Self::UsbAudioIn => "USB_AUDIO_IN",
        }
    }
}

/// Header (type, flags, length, sequence) plus payload; `None` when too long.
pub fn frame_bytes(kind: FrameType, payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD {
        return None;
    }
    let mut bytes = vec![0; HEADER_SIZE];
    bytes[..2].copy_from_slice(&(kind as u16).to_le_bytes());
    bytes[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(payload);
    Some(bytes)
}
