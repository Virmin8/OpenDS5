// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
// Copyright (C) 2026 Antonio <bleader93@gmail.com>
//! DualSense controllers as Windows shows them: finding, using and
//! disconnecting them.

use super::daemon::{Found, LinkEvents};
use super::io::{Channel, Event, narrow, open, owned, wide};
use super::parse::{address_in_instance, address_in_path, address_value, format_address};
use super::system::prioritize;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use vds_core::bridge::Bluetooth;
use vds_core::log::{Level, Logger, Scope};
use vds_core::{Error, Result};
use vds_protocol::packet::{BT_HAPTICS_REPORT_ID, fill_feature_report_checksum};
use vds_usbip::profile::{DS5, DSE, Profile};
use windows_sys::Win32::Devices::Bluetooth::*;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Devices::Properties::DEVPKEY_Device_InstanceId;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows_sys::Win32::System::IO::{CancelIoEx, DeviceIoControl};

/// Part of the path of every Bluetooth HID device.
const BLUETOOTH_HID: &str = "{00001124-0000-1000-8000-00805f9b34fb}";
const INPUT_PREFIX: u8 = 0xa1;
/// A controller sends input all the time; silence means it is gone.
const INPUT_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_QUEUED: usize = 64;
/// Old audio is worthless, so more than this is dropped.
const MAX_QUEUED_AUDIO: usize = 4;
/// From bthioctl.h; takes the device's address.
const IOCTL_BTH_DISCONNECT_DEVICE: u32 = 0x41000c;

fn fail(what: &str, error: impl std::fmt::Display) -> Error {
    Error(format!("{what}: {error}"))
}

fn last_error(what: &str) -> Error {
    fail(what, io::Error::last_os_error())
}

fn size_of<T>() -> u32 {
    std::mem::size_of::<T>() as u32
}

/// The paths of all HID devices that are there.
fn hid_paths() -> Result<Vec<String>> {
    // SAFETY: plain values and buffers of the sizes passed.
    unsafe {
        let mut class = std::mem::zeroed();
        HidD_GetHidGuid(&mut class);
        loop {
            let mut size = 0;
            let present = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
            let status = CM_Get_Device_Interface_List_SizeW(&mut size, &class, null_mut(), present);
            if status != CR_SUCCESS {
                return Err(fail("listing HID devices failed", status));
            }
            let mut list = vec![0; size as usize];
            match CM_Get_Device_Interface_ListW(&class, null_mut(), list.as_mut_ptr(), size, present) {
                CR_SUCCESS => {
                    let paths = list.split(|unit| *unit == 0).filter(|path| !path.is_empty());
                    return Ok(paths.map(String::from_utf16_lossy).collect());
                }
                // Another device came in between.
                CR_BUFFER_SMALL => {}
                status => return Err(fail("listing HID devices failed", status)),
            }
        }
    }
}

fn capabilities(device: &OwnedHandle) -> Result<HIDP_CAPS> {
    // SAFETY: a valid device; the data is freed after use.
    unsafe {
        let mut data = 0;
        if !HidD_GetPreparsedData(device.as_raw_handle(), &mut data) {
            return Err(last_error("reading the HID capabilities failed"));
        }
        let mut caps = std::mem::zeroed();
        let status = HidP_GetCaps(data, &mut caps);
        HidD_FreePreparsedData(data);
        match status {
            HIDP_STATUS_SUCCESS => Ok(caps),
            status => Err(fail("reading the HID capabilities failed", status)),
        }
    }
}

/// The model of a DualSense's gamepad device.
fn model(path: &str) -> Option<&'static Profile> {
    const DESKTOP_PAGE: u16 = 1;
    const GAMEPAD: u16 = 5;
    let device = open(path, 0, 0).ok()?;
    // SAFETY: a valid device and a structure that knows its size.
    let attributes = unsafe {
        let mut attributes: HIDD_ATTRIBUTES = std::mem::zeroed();
        attributes.Size = size_of::<HIDD_ATTRIBUTES>();
        HidD_GetAttributes(device.as_raw_handle(), &mut attributes).then_some(attributes)?
    };
    let model = [&DS5, &DSE].into_iter().find(|model| {
        (model.vendor_id, model.product_id) == (attributes.VendorID, attributes.ProductID)
    })?;
    let caps = capabilities(&device).ok()?;
    (caps.UsagePage == DESKTOP_PAGE && caps.Usage == GAMEPAD).then_some(model)
}

fn instance_id(path: &str) -> Option<String> {
    let mut id = [0u16; MAX_DEVICE_ID_LEN as usize + 1];
    let (mut kind, mut size) = (0, std::mem::size_of_val(&id) as u32);
    // SAFETY: a NUL-terminated path and a buffer of the size passed.
    let status = unsafe {
        CM_Get_Device_Interface_PropertyW(
            wide(path).as_ptr(), &DEVPKEY_Device_InstanceId, &mut kind, id.as_mut_ptr().cast(), &mut size, 0,
        )
    };
    (status == CR_SUCCESS).then(|| narrow(&id))
}

/// Looks for the address in the device's ID and those of its parents.
fn address_by_instance(instance: &str) -> Option<String> {
    let mut node = 0;
    // SAFETY: a NUL-terminated ID, and buffers of the sizes passed.
    unsafe {
        if CM_Locate_DevNodeW(&mut node, wide(instance).as_ptr(), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return None;
        }
        for _ in 0..6 {
            let mut id = [0u16; MAX_DEVICE_ID_LEN as usize + 1];
            if CM_Get_Device_IDW(node, id.as_mut_ptr(), id.len() as u32, 0) == CR_SUCCESS
                && let Some(address) = address_in_instance(&narrow(&id))
            {
                return Some(address);
            }
            let child = node;
            if CM_Get_Parent(&mut node, child, 0) != CR_SUCCESS {
                return None;
            }
        }
    }
    None
}

fn bluetooth_info(address: &str) -> Option<BLUETOOTH_DEVICE_INFO> {
    // SAFETY: a structure that knows its size.
    unsafe {
        let mut info: BLUETOOTH_DEVICE_INFO = std::mem::zeroed();
        info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>();
        info.Address.Anonymous.ullLong = address_value(address)?;
        (BluetoothGetDeviceInfo(null_mut(), &mut info) == ERROR_SUCCESS).then_some(info)
    }
}

fn default_name(model: &Profile) -> &'static str {
    if std::ptr::eq(model, &DSE) {
        "DualSense Edge Wireless Controller"
    } else {
        "DualSense Wireless Controller"
    }
}

/// The controllers that can be opened.
pub fn connected() -> Result<Vec<Found>> {
    let mut found: Vec<Found> = Vec::new();
    for path in hid_paths()? {
        if !path.to_ascii_lowercase().contains(BLUETOOTH_HID) {
            continue;
        }
        let Some(model) = model(&path) else { continue };
        let Some(instance) = instance_id(&path) else { continue };
        let Some(address) = address_in_path(&path).or_else(|| address_by_instance(&instance)) else {
            continue;
        };
        if found.iter().any(|other| other.address == address) {
            continue;
        }
        let info = bluetooth_info(&address);
        let name = info.as_ref().map(|info| narrow(&info.szName)).filter(|name| !name.is_empty());
        found.push(Found {
            name: name.unwrap_or_else(|| default_name(model).into()),
            connected: info.is_none_or(|info| info.fConnected != 0),
            address,
            model,
            path,
            instance,
        });
    }
    Ok(found)
}

/// The controllers that can be opened and those that are only paired.
pub fn known() -> Result<Vec<Found>> {
    let mut found = connected()?;
    // SAFETY: structures that know their size; the search is closed.
    unsafe {
        let mut search: BLUETOOTH_DEVICE_SEARCH_PARAMS = std::mem::zeroed();
        search.dwSize = size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>();
        search.fReturnAuthenticated = 1;
        search.fReturnRemembered = 1;
        search.fReturnConnected = 1;
        let mut info: BLUETOOTH_DEVICE_INFO = std::mem::zeroed();
        info.dwSize = size_of::<BLUETOOTH_DEVICE_INFO>();
        let handle = BluetoothFindFirstDevice(&search, &mut info);
        let mut more = !handle.is_null();
        while more {
            let name = narrow(&info.szName);
            let address = format_address(info.Address.Anonymous.ullLong);
            let model = [&DS5, &DSE].into_iter().find(|model| default_name(model) == name);
            if let Some(model) = model
                && !found.iter().any(|other| other.address == address)
            {
                found.push(Found {
                    address, name, model, connected: false, path: String::new(), instance: String::new(),
                });
            }
            more = BluetoothFindNextDevice(handle, &mut info) != 0;
        }
        let error = GetLastError();
        if !handle.is_null() {
            BluetoothFindDeviceClose(handle);
        }
        // A controller that is there is enough to go on.
        if found.is_empty() && ![ERROR_NO_MORE_ITEMS, ERROR_SUCCESS].contains(&error) {
            let error = io::Error::from_raw_os_error(error as i32);
            return Err(fail("listing Bluetooth devices failed", error));
        }
    }
    Ok(found)
}

/// Ends a controller's Bluetooth connection; false when no radio has it.
pub fn disconnect(address: &str) -> Result<bool> {
    let value = address_value(address).ok_or_else(|| fail("invalid Bluetooth address", address))?;
    // SAFETY: every radio handle is closed once, and the search too.
    unsafe {
        let search = BLUETOOTH_FIND_RADIO_PARAMS { dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() };
        let mut radio = null_mut();
        let radios = BluetoothFindFirstRadio(&search, &mut radio);
        let mut more = !radios.is_null();
        let mut disconnected = false;
        while more && !disconnected {
            if let Ok(radio) = owned(radio) {
                let input: *const c_void = (&raw const value).cast();
                let mut returned = 0;
                disconnected = DeviceIoControl(
                    radio.as_raw_handle(), IOCTL_BTH_DISCONNECT_DEVICE, input, size_of::<u64>(),
                    null_mut(), 0, &mut returned, null_mut(),
                ) != 0;
            }
            radio = null_mut();
            more = !disconnected && BluetoothFindNextRadio(radios, &mut radio) != 0;
        }
        if !radios.is_null() {
            BluetoothFindRadioClose(radios);
        }
        Ok(disconnected)
    }
}

#[derive(Default)]
struct Output {
    queue: VecDeque<Vec<u8>>,
    error: Option<String>,
}

/// Reports waiting to be sent.
#[derive(Default)]
struct OutputQueue {
    output: Mutex<Output>,
    changed: Condvar,
}

impl OutputQueue {
    fn lock(&self) -> MutexGuard<'_, Output> {
        self.output.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// False when it is full.
    fn push(&self, report: Vec<u8>) -> Result<bool> {
        let is_audio = |report: &Vec<u8>| report.first() == Some(&BT_HAPTICS_REPORT_ID);
        let mut output = self.lock();
        if let Some(error) = &output.error {
            return Err(Error(error.clone()));
        }
        if is_audio(&report) {
            let queued = output.queue.iter().filter(|report| is_audio(report)).count();
            if queued >= MAX_QUEUED_AUDIO
                && let Some(oldest) = output.queue.iter().position(is_audio)
            {
                output.queue.remove(oldest);
            }
        }
        if output.queue.len() >= MAX_QUEUED {
            return Ok(false);
        }
        output.queue.push_back(report);
        self.changed.notify_one();
        Ok(true)
    }

    /// The next report; none once it was closed.
    fn pop(&self) -> Option<Vec<u8>> {
        let idle = |output: &mut Output| output.queue.is_empty() && output.error.is_none();
        let wait = self.changed.wait_while(self.lock(), idle);
        let mut output = wait.unwrap_or_else(PoisonError::into_inner);
        if output.error.is_some() { None } else { output.queue.pop_front() }
    }

    fn close(&self, reason: String) {
        self.lock().error.get_or_insert(reason);
        self.changed.notify_all();
    }
}

enum Feature {
    Get(u8),
    Set(Vec<u8>),
}

/// The device's feature reports. Its calls wait for the controller.
struct Features {
    device: OwnedHandle,
    length: usize,
}

impl Features {
    fn get(&self, id: u8) -> Result<Vec<u8>> {
        let mut report = vec![0; self.length];
        report[0] = id;
        // SAFETY: a buffer of the length passed.
        let done = unsafe {
            HidD_GetFeature(self.device.as_raw_handle(), report.as_mut_ptr().cast(), report.len() as u32)
        };
        if done { Ok(report) } else { Err(last_error(&format!("feature get report_id={id} failed"))) }
    }

    fn set(&self, mut report: Vec<u8>) -> Result<()> {
        let id = report[0];
        if report.len() > self.length {
            return Err(fail(&format!("feature set report_id={id} failed"), "report too large"));
        }
        report.resize(self.length, 0);
        fill_feature_report_checksum(&mut report);
        // SAFETY: a buffer of the length passed.
        let done = unsafe {
            HidD_SetFeature(self.device.as_raw_handle(), report.as_ptr().cast(), report.len() as u32)
        };
        if done { Ok(()) } else { Err(last_error(&format!("feature set report_id={id} failed"))) }
    }
}

/// An open controller. Each direction has its own thread, so a slow
/// controller never holds up the main loop.
pub struct Link {
    output_length: usize,
    output: Arc<OutputQueue>,
    features: Option<Sender<Feature>>,
    feature_device: Arc<Features>,
    stop: Arc<Event>,
    threads: Vec<JoinHandle<()>>,
}

impl Link {
    /// Also returns the feature reports in `wanted`, as far as they can be
    /// read.
    pub fn open(
        path: &str, wanted: &[u8], events: Arc<dyn LinkEvents>, logger: Arc<dyn Logger>,
    ) -> Result<(Self, Vec<Vec<u8>>)> {
        let device = |flags| {
            open(path, GENERIC_READ | GENERIC_WRITE, flags)
                .map_err(|error| fail(&format!("failed to open HID device {path}"), error))
        };
        let channel_for = |device| Channel::new(device).map_err(|error| fail("HID event failed", error));
        let input = device(FILE_FLAG_OVERLAPPED)?;
        let caps = capabilities(&input)?;
        let lengths = [caps.InputReportByteLength, caps.OutputReportByteLength, caps.FeatureReportByteLength];
        if lengths.contains(&0) {
            return Err(fail("HID device has incomplete report capabilities", path));
        }
        let [input_length, output_length, feature_length] = lengths.map(usize::from);
        let mut input = channel_for(input)?;
        let mut writer = channel_for(device(FILE_FLAG_OVERLAPPED)?)?;
        let feature_device = Arc::new(Features { device: device(0)?, length: feature_length });
        let stop = Arc::new(Event::new().map_err(|error| fail("HID event failed", error))?);

        let warn = |logger: &dyn Logger, error: Error| logger.log(Scope::Usb, Level::Warn, &error.0);
        let mut reports = Vec::new();
        for id in wanted {
            match feature_device.get(*id) {
                Ok(report) => reports.push(report),
                Err(error) => warn(&*logger, error),
            }
        }

        let output = Arc::new(OutputQueue::default());
        let (features, requests) = channel();
        let reader = {
            let (stop, events) = (stop.clone(), events.clone());
            std::thread::spawn(move || {
                prioritize();
                let mut report = vec![0; input_length + 1];
                report[0] = INPUT_PREFIX;
                loop {
                    match input.read(&mut report[1..], Some(&stop), Some(INPUT_TIMEOUT)) {
                        Ok(size) if size > 0 => events.input(report[..=size].to_vec()),
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => return,
                        Ok(_) => return events.lost("HID read returned nothing".into()),
                        Err(error) => return events.lost(format!("HID read failed: {error}")),
                    }
                }
            })
        };
        let sender = {
            let (stop, events, output) = (stop.clone(), events.clone(), output.clone());
            std::thread::spawn(move || {
                prioritize();
                while let Some(report) = output.pop() {
                    match writer.write(&report, Some(&stop), None) {
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => return,
                        Err(error) => {
                            let reason = format!("HID write failed: {error}");
                            output.close(reason.clone());
                            return events.lost(reason);
                        }
                    }
                }
            })
        };
        let asker = {
            let device = feature_device.clone();
            std::thread::spawn(move || {
                for request in requests {
                    let result = match request {
                        Feature::Get(id) => device.get(id).map(|report| events.feature(report)),
                        Feature::Set(report) => device.set(report),
                    };
                    if let Err(error) = result {
                        warn(&*logger, error);
                    }
                }
            })
        };
        let threads = vec![reader, sender, asker];
        Ok((Self { output_length, output, features: Some(features), feature_device, stop, threads }, reports))
    }

    fn ask(&self, request: Feature) -> Result<()> {
        let sent = self.features.as_ref().is_some_and(|features| features.send(request).is_ok());
        if sent { Ok(()) } else { Err(Error("HID feature thread stopped".into())) }
    }
}

impl Bluetooth for Link {
    fn try_send(&mut self, report: &[u8]) -> Result<bool> {
        if report.len() > self.output_length {
            let sizes = format!("{} > {}", report.len(), self.output_length);
            return Err(fail("HID output report too large", sizes));
        }
        // Windows only takes reports of the full length.
        let mut padded = vec![0; self.output_length];
        padded[..report.len()].copy_from_slice(report);
        self.output.push(padded)
    }

    /// The answer comes through [`LinkEvents::feature`].
    fn get_feature(&mut self, id: u8) -> Result<Option<Vec<u8>>> {
        self.ask(Feature::Get(id)).map(|()| None)
    }

    fn set_feature(&mut self, report: &[u8]) -> Result<()> {
        if report.is_empty() { Ok(()) } else { self.ask(Feature::Set(report.to_vec())) }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.set();
        self.output.close("closed".into());
        self.features = None;
        for thread in self.threads.drain(..) {
            while !thread.is_finished() {
                // The feature thread may be waiting for the controller.
                // SAFETY: a valid device handle.
                unsafe { CancelIoEx(self.feature_device.device.as_raw_handle(), std::ptr::null()) };
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = thread.join();
        }
    }
}
