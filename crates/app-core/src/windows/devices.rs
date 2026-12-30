// SPDX-License-Identifier: AGPL-3.0-only
//! The devices that offer an interface.

use super::{handle, owned, text};
use crate::Result;
use crate::bridge::HidDevice;
use std::mem::size_of;
use std::os::windows::io::OwnedHandle;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetManufacturerString, HidD_GetProductString,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::core::{GUID, HSTRING};

struct List(HDEVINFO);

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: it is destroyed once.
        let _ = unsafe { SetupDiDestroyDeviceInfoList(self.0) };
    }
}

/// The paths of the devices that are there.
pub(super) fn paths(interface: &GUID) -> Result<Vec<String>> {
    // SAFETY: the structures have the sizes they say, and the path starts
    // after the size in the buffer, which is aligned for it.
    unsafe {
        let list = List(SetupDiGetClassDevsW(Some(interface), None, None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE)?);
        let device = |index: u32| {
            let mut device = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            SetupDiEnumDeviceInterfaces(list.0, None, interface, index, &mut device).ok()?;
            let mut size = 0;
            // Fails, but tells the size.
            let _ = SetupDiGetDeviceInterfaceDetailW(list.0, &device, None, 0, Some(&mut size), None);
            let mut buffer = vec![0u32; (size as usize).div_ceil(4).max(2)];
            let detail = buffer.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            let found = SetupDiGetDeviceInterfaceDetailW(list.0, &device, Some(detail), size, None, None).is_ok();
            let units = std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>(), buffer.len() * 2);
            // An entry without a path must not end the list.
            Some(found.then(|| text(&units[2..])))
        };
        Ok((0..).map_while(device).flatten().collect())
    }
}

/// `access` 0 only asks about the device, which always works.
pub(super) fn open(path: &str, access: u32, flags: FILE_FLAGS_AND_ATTRIBUTES) -> Result<OwnedHandle> {
    let sharing = FILE_SHARE_READ | FILE_SHARE_WRITE;
    // SAFETY: a plain call; the handle has no other owner.
    Ok(owned(unsafe { CreateFileW(&HSTRING::from(path), access, sharing, None, OPEN_EXISTING, flags, None) }?))
}

/// The interface's number in a path with "&mi_03".
fn interface_number(path: &str) -> i32 {
    let number = path.to_lowercase().split_once("&mi_").and_then(|(_, rest)| i32::from_str_radix(rest.get(..2)?, 16).ok());
    number.unwrap_or(-1)
}

/// The controllers and other input devices, for the diagnostics.
pub fn hid_devices() -> Vec<HidDevice> {
    // SAFETY: a plain call.
    let paths = paths(&unsafe { HidD_GetHidGuid() }).unwrap_or_else(|error| {
        log::warn!("Listing the input devices failed: {error}");
        vec![]
    });
    let mut devices: Vec<_> = paths.into_iter().filter_map(|path| {
        let device = open(&path, 0, FILE_FLAGS_AND_ATTRIBUTES(0)).ok()?;
        let mut ids = HIDD_ATTRIBUTES { Size: size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
        let (mut product, mut manufacturer) = ([0u16; 127], [0u16; 127]);
        let size = size_of_val(&product) as u32;
        // SAFETY: the sizes are those of the buffers.
        unsafe {
            if !HidD_GetAttributes(handle(&device), &mut ids) {
                return None;
            }
            // Empty when the device has none.
            HidD_GetProductString(handle(&device), product.as_mut_ptr().cast(), size);
            HidD_GetManufacturerString(handle(&device), manufacturer.as_mut_ptr().cast(), size);
        }
        Some(HidDevice {
            vendor_id: ids.VendorID,
            product_id: ids.ProductID,
            product: text(&product),
            manufacturer: text(&manufacturer),
            interface: interface_number(&path),
            path,
        })
    }).collect();
    devices.sort_by(|a, b| a.path.cmp(&b.path));
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interfaces() {
        assert_eq!(interface_number(r"\\?\hid#vid_054c&pid_0ce6&mi_03#8&1"), 3);
        assert_eq!(interface_number(r"\\?\HID#VID_054C&MI_0a"), 10);
        assert_eq!(interface_number(r"\\?\hid#vid_054c&mi_"), -1);
        // Whatever is there, listing it works.
        for device in hid_devices() {
            assert!(device.path.starts_with(r"\\"), "{}", device.path);
        }
        assert!(paths(&GUID::from_u128(1)).unwrap().is_empty());
    }
}
