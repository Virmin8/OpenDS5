// SPDX-License-Identifier: AGPL-3.0-only
//! The connection to a Pico with the DS5 Bridge firmware, over WinUSB.

use super::{devices, handle};
use crate::bridge::Transport;
use crate::protocol::{REPORT_LENGTH, Report};
use crate::{Error, Result};
use std::os::windows::io::OwnedHandle;
use windows::Win32::Devices::Usb::{
    WINUSB_INTERFACE_HANDLE, WINUSB_SETUP_PACKET, WinUsb_ControlTransfer, WinUsb_Free, WinUsb_Initialize,
};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows::core::GUID;

/// The current firmware's interface, then the one of older versions, which
/// other interfaces share.
const INTERFACES: [GUID; 2] = [
    GUID::from_u128(0xe4c8b2a9_87f5_4c4c_9e52_2b4c1b8b4f62), GUID::from_u128(0xd5b7c5f4_8a68_4a86_9e31_1e5fa7b1d5b0),
];
const INTERFACE_NUMBER: u16 = 5;
const INTERFACE_MARK: &str = "mi_05";
const FROM_DEVICE: u8 = 0xc1;
const TO_DEVICE: u8 = 0x41;
const GET_REPORT: u8 = 0x31;
const SET_REPORT: u8 = 0x32;

pub struct Pico {
    path: String,
    usb: WINUSB_INTERFACE_HANDLE,
    /// Has to stay open as long as `usb`.
    _device: OwnedHandle,
}

// SAFETY: WinUSB handles can be used from any thread.
unsafe impl Send for Pico {}

impl Pico {
    pub fn open() -> Result<Self> {
        let mut problem = None;
        for interface in &INTERFACES {
            for path in devices::paths(interface)?.into_iter().filter(|path| path.to_lowercase().contains(INTERFACE_MARK)) {
                match Self::at(path) {
                    Ok(pico) => return Ok(pico),
                    Err(error) => problem = Some(error),
                }
            }
        }
        Err(match problem {
            None => "DS5 Bridge WinUSB interface was not found.".into(),
            Some(error) => format!("DS5 Bridge WinUSB interface could not be opened: {error}").into(),
        })
    }

    fn at(path: String) -> Result<Self> {
        let device = devices::open(&path, GENERIC_READ.0 | GENERIC_WRITE.0, FILE_FLAG_OVERLAPPED)?;
        let mut usb = WINUSB_INTERFACE_HANDLE::default();
        // SAFETY: the device is open.
        unsafe { WinUsb_Initialize(handle(&device), &mut usb) }?;
        Ok(Self { path, usb, _device: device })
    }

    fn transfer(&self, request_type: u8, request: u8, report_id: u8, report: &mut Report) -> windows::core::Result<usize> {
        let setup = WINUSB_SETUP_PACKET {
            RequestType: request_type,
            Request: request,
            Value: report_id.into(),
            Index: INTERFACE_NUMBER,
            Length: REPORT_LENGTH as u16,
        };
        let mut size = 0;
        // SAFETY: both handles are open, and the report has the length given.
        unsafe { WinUsb_ControlTransfer(self.usb, setup, Some(report), Some(&mut size), None) }?;
        Ok(size as usize)
    }
}

impl Drop for Pico {
    fn drop(&mut self) {
        // SAFETY: it is freed once, before the device closes.
        let _ = unsafe { WinUsb_Free(self.usb) };
    }
}

impl Transport for Pico {
    fn path(&self) -> &str {
        &self.path
    }

    fn get(&mut self, report_id: u8) -> Result<Vec<u8>> {
        let mut report = [0; REPORT_LENGTH];
        let size = self.transfer(FROM_DEVICE, GET_REPORT, report_id, &mut report)
            .map_err(|error| Error::from(format!("WinUSB bridge GET_REPORT failed: {error}")))?;
        Ok(report[..size.min(REPORT_LENGTH)].to_vec())
    }

    fn send(&mut self, report: &Report) -> Result<()> {
        self.transfer(TO_DEVICE, SET_REPORT, report[0], &mut report.to_owned()).map(drop)
            .map_err(|error| format!("WinUSB bridge SET_REPORT failed: {error}").into())
    }
}
