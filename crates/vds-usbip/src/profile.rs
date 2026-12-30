// SPDX-License-Identifier: MIT
//! USB identities the virtual device can take.

use crate::{ds5_usb as ds5, persona_usb as persona};
use vds_protocol::persona::HostPersona;

/// Interfaces, endpoints and mixer units of the DualSense audio function.
#[derive(Clone, Copy, Debug)]
pub struct Audio {
    pub control_interface: u8,
    pub out_interface: u8,
    pub in_interface: u8,
    pub out_endpoint: u8,
    pub in_endpoint: u8,
    pub speaker_unit: u8,
    pub mic_unit: u8,
}

#[derive(Debug)]
pub struct Profile {
    pub name: &'static str,
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_version: u16,
    /// Class, subclass, protocol.
    pub device_class: [u8; 3],
    pub max_packet_size0: u8,
    pub manufacturer: &'static str,
    pub product: &'static str,
    pub configuration: &'static [u8],
    /// Empty for Xbox 360, which is not a HID device.
    pub hid: &'static [u8],
    pub hid_report: &'static [u8],
    /// Carries the controller reports.
    pub hid_interface: u8,
    pub hid_in_endpoint: u8,
    pub hid_out_endpoint: u8,
    pub hid_in_interval_us: u64,
    pub audio: Option<Audio>,
}

impl Profile {
    /// What the host sees for `persona`; DualSense keeps the controller's own
    /// model.
    pub fn for_persona(persona: HostPersona, dualsense: &'static Self) -> &'static Self {
        match persona {
            HostPersona::DualSense => dualsense,
            HostPersona::Ds4 => &DS4,
            HostPersona::Xbox360 => &X360,
        }
    }

    /// Class, subclass and protocol of each interface.
    pub fn interfaces(&self) -> impl Iterator<Item = [u8; 3]> {
        let mut rest = self.configuration;
        std::iter::from_fn(move || {
            while let [length, kind, ..] = *rest {
                let descriptor = rest;
                rest = &rest[usize::from(length)..];
                // An interface, in its first setting.
                if let ([_, _, _, 0, _, class, subclass, protocol, ..], 4) = (descriptor, kind) {
                    return Some([*class, *subclass, *protocol]);
                }
            }
            None
        })
    }
}

const SONY: &str = "Sony Interactive Entertainment";
const DUALSENSE_AUDIO: Option<Audio> = Some(Audio {
    control_interface: 0,
    out_interface: 1,
    in_interface: 2,
    out_endpoint: 0x01,
    in_endpoint: 0x82,
    speaker_unit: 2,
    mic_unit: 5,
});

pub static DS5: Profile = Profile {
    name: "ds5",
    vendor_id: 0x054c,
    product_id: 0x0ce6,
    device_version: 0x0100,
    device_class: [0; 3],
    max_packet_size0: 64,
    manufacturer: SONY,
    product: "DualSense Wireless Controller",
    configuration: &ds5::DS5_CONFIGURATION,
    hid: &ds5::DS5_HID,
    hid_report: &ds5::DS5_HID_REPORT,
    hid_interface: 3,
    hid_in_endpoint: 0x84,
    hid_out_endpoint: 0x03,
    hid_in_interval_us: 4000,
    audio: DUALSENSE_AUDIO,
};

pub static DSE: Profile = Profile {
    name: "dse",
    vendor_id: 0x054c,
    product_id: 0x0df2,
    device_version: 0x0100,
    device_class: [0; 3],
    max_packet_size0: 64,
    manufacturer: SONY,
    product: "DualSense Edge Wireless Controller",
    configuration: &ds5::DSE_CONFIGURATION,
    hid: &ds5::DSE_HID,
    hid_report: &ds5::DSE_HID_REPORT,
    hid_interface: 3,
    hid_in_endpoint: 0x84,
    hid_out_endpoint: 0x03,
    hid_in_interval_us: 1000,
    audio: DUALSENSE_AUDIO,
};

pub static DS4: Profile = Profile {
    name: "ds4",
    vendor_id: 0x054c,
    product_id: 0x09cc,
    device_version: 0x0100,
    device_class: [0; 3],
    max_packet_size0: 64,
    manufacturer: SONY,
    product: "Wireless Controller",
    configuration: &persona::DS4_CONFIGURATION,
    hid: &persona::DS4_HID,
    hid_report: &persona::DS4_HID_REPORT,
    hid_interface: 0,
    hid_in_endpoint: 0x84,
    hid_out_endpoint: 0x03,
    hid_in_interval_us: 4000,
    audio: None,
};

pub static X360: Profile = Profile {
    name: "x360",
    vendor_id: 0x045e,
    product_id: 0x028e,
    device_version: 0x0114,
    device_class: [0xff; 3],
    max_packet_size0: 8,
    manufacturer: "Microsoft Corporation",
    product: "Controller",
    configuration: &persona::X360_CONFIGURATION,
    hid: &[],
    hid_report: &[],
    hid_interface: 0,
    hid_in_endpoint: 0x81,
    hid_out_endpoint: 0x01,
    hid_in_interval_us: 4000,
    audio: None,
};
