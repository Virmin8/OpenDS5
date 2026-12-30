// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! What vdsd asks BlueZ over D-Bus, and which bluetoothd is running.

use dbus::arg::{PropMap, prop_cast};
use dbus::blocking::Connection;
use dbus::blocking::stdintf::org_freedesktop_dbus::ObjectManager;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use vds_core::config::{ControllerTarget, Profile, normalize_address};
use vds_core::{Error, Result};

const SERVICE: &str = "org.bluez";
const DEVICE: &str = "org.bluez.Device1";
const TIMEOUT: Duration = Duration::from_secs(25);

fn fail(what: &str) -> impl Fn(dbus::Error) -> Error {
    move |error| Error(format!("{what}: {}", error.message().unwrap_or("unknown D-Bus error")))
}

fn system_bus() -> Result<Connection> {
    Connection::new_system().map_err(fail("failed to connect to system D-Bus"))
}

/// Every device BlueZ knows: object path and properties.
fn devices(bus: &Connection) -> Result<Vec<(dbus::Path<'static>, PropMap)>> {
    let objects = bus
        .with_proxy(SERVICE, "/", TIMEOUT)
        .get_managed_objects()
        .map_err(fail("failed to query BlueZ objects"))?;
    Ok(objects
        .into_iter()
        .filter_map(|(path, mut interfaces)| Some((path, interfaces.remove(DEVICE)?)))
        .collect())
}

fn text<'a>(device: &'a PropMap, name: &str) -> Option<&'a str> {
    prop_cast::<String>(device, name).map(String::as_str)
}

fn address(device: &PropMap) -> Option<String> {
    normalize_address(text(device, "Address")?).ok()
}

fn find(bus: &Connection, wanted: &str) -> Result<Option<(dbus::Path<'static>, PropMap)>> {
    let wanted = normalize_address(wanted)?;
    Ok(devices(bus)?.into_iter().find(|(_, device)| address(device).as_ref() == Some(&wanted)))
}

pub fn modalias(address: &str) -> Result<Option<String>> {
    let device = find(&system_bus()?, address)?;
    Ok(device.and_then(|(_, device)| text(&device, "Modalias").map(String::from)))
}

/// A paired DualSense.
fn target(device: &PropMap) -> Option<ControllerTarget> {
    let flag = |name| prop_cast::<bool>(device, name).copied().unwrap_or(false);
    let address = address(device).filter(|_| flag("Paired"))?;
    let profile = Profile::from_modalias(text(device, "Modalias")?)?;
    let name = text(device, "Name").or(text(device, "Alias")).filter(|name| !name.is_empty());
    Some(ControllerTarget {
        name: name.unwrap_or(&address).into(),
        address,
        profile,
        online: flag("Connected"),
    })
}

/// Paired DualSense controllers, sorted by address.
pub fn targets() -> Result<Vec<ControllerTarget>> {
    let devices = devices(&system_bus()?)?;
    let mut targets: Vec<_> = devices.iter().filter_map(|(_, device)| target(device)).collect();
    targets.sort_by(|a, b| a.address.cmp(&b.address));
    Ok(targets)
}

/// Drops the Bluetooth link, which turns a DualSense off; false when BlueZ
/// does not know the device.
pub fn disconnect(address: &str) -> Result<bool> {
    let bus = system_bus()?;
    let Some((path, _)) = find(&bus, address)? else { return Ok(false) };
    bus.with_proxy(SERVICE, path, TIMEOUT)
        .method_call::<(), _, _, _>(DEVICE, "Disconnect", ())
        .map_err(fail("failed to disconnect BlueZ device"))?;
    Ok(true)
}

/// Whether a kernel HID driver has the controller, i.e. BlueZ's input plugin
/// took its connection.
pub fn hid_device_present(address: &str) -> bool {
    let Ok(devices) = fs::read_dir("/sys/bus/hid/devices") else { return false };
    devices.flatten().any(|device| {
        device.file_name().as_bytes().starts_with(b"0005:")
            && fs::read_to_string(device.path().join("uevent"))
                .is_ok_and(|uevent| hid_address(&uevent).as_deref() == Some(address))
    })
}

fn hid_address(uevent: &str) -> Option<String> {
    let address = uevent.lines().find_map(|line| line.strip_prefix("HID_UNIQ="))?;
    normalize_address(address).ok()
}

/// Whether the running bluetoothd has its input plugin, i.e. was not started
/// with --noplugin=input or -P input. `None` when none is running.
pub fn input_plugin_enabled() -> Option<bool> {
    fs::read_dir("/proc").ok()?.flatten().find_map(|process| {
        process.file_name().to_str()?.parse::<u32>().ok()?;
        let comm = fs::read_to_string(process.path().join("comm")).ok()?;
        if comm.trim_end() != "bluetoothd" {
            return None;
        }
        let command = fs::read(process.path().join("cmdline")).unwrap_or_default();
        Some(!disables_input(&String::from_utf8_lossy(&command)))
    })
}

/// `command` is NUL-separated, as in /proc.
fn disables_input(command: &str) -> bool {
    let input = |list: &str| list.split([',', ' ']).any(|plugin| plugin == "input");
    let mut args = command.split('\0');
    while let Some(arg) = args.next() {
        let list = match arg {
            "--noplugin" | "-P" => args.clone().next(),
            _ => arg.strip_prefix("--noplugin=").or(arg.strip_prefix("-P")),
        };
        if list.is_some_and(input) {
            return true;
        }
    }
    false
}

/// Runs the script that restarts bluetoothd with or without its input plugin.
pub fn set_input_plugin(script: &Path, enabled: bool) -> Result<()> {
    let action = if enabled { "enable-input" } else { "disable-input" };
    let script_name = script.display();
    let status = Command::new(script)
        .args(["--restart", action])
        .status()
        .map_err(|error| Error(format!("failed to run {script_name}: {error}")))?;
    match status.code() {
        Some(0) => Ok(()),
        Some(code) => Err(Error(format!("{script_name} {action} exited with status {code}"))),
        None => Err(Error(format!("{script_name} {action} terminated abnormally"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::arg::{RefArg, Variant};

    #[test]
    fn bluetoothd_command_line() {
        for (command, disabled) in [
            ("/usr/lib/bluetooth/bluetoothd\0", false),
            ("bluetoothd\0--noplugin=input\0", true),
            ("bluetoothd\0--noplugin=sap,input,hog\0", true),
            ("bluetoothd\0--noplugin=sap\0-d\0", false),
            ("bluetoothd\0--noplugin\0input\0", true),
            ("bluetoothd\0-P\0hog,input\0", true),
            ("bluetoothd\0-Pinput\0", true),
            ("bluetoothd\0-P\0", false),
            ("bluetoothd\0--plugin=input\0", false),
            ("", false),
        ] {
            assert_eq!(disables_input(command), disabled, "{command:?}");
        }
    }

    #[test]
    fn hid_owner() {
        let uevent = "DRIVER=playstation\nHID_ID=0005:0000054C:00000CE6\n\
                      HID_NAME=DualSense Wireless Controller\nHID_UNIQ=AA:bb:cc:dd:ee:0F\n";
        assert_eq!(hid_address(uevent).as_deref(), Some("aa:bb:cc:dd:ee:0f"));
        assert_eq!(hid_address("HID_UNIQ=\n"), None);
        assert_eq!(hid_address("HID_ID=1\n"), None);
    }

    #[test]
    fn target_from_properties() {
        let device = |changes: &[(&str, Option<Box<dyn RefArg>>)]| {
            let text = |value: &str| Some(Box::new(value.to_string()) as Box<dyn RefArg>);
            let mut properties = PropMap::new();
            let base = [
                ("Address", text("AA:BB:CC:DD:EE:0F")),
                ("Name", text("DualSense")),
                ("Alias", text("Mine")),
                ("Modalias", text("usb:v054Cp0CE6d0100")),
                ("Paired", Some(Box::new(true) as Box<dyn RefArg>)),
                ("Connected", Some(Box::new(true) as Box<dyn RefArg>)),
            ];
            let changes = changes.iter().map(|(k, v)| (*k, v.as_ref().map(|v| v.box_clone())));
            for (name, value) in base.into_iter().chain(changes) {
                match value {
                    Some(value) => properties.insert(name.into(), Variant(value)),
                    None => properties.remove(name),
                };
            }
            target(&properties)
        };
        let expected = ControllerTarget {
            address: "aa:bb:cc:dd:ee:0f".into(),
            name: "DualSense".into(),
            profile: Profile::Ds5,
            online: true,
        };
        assert_eq!(device(&[]), Some(expected.clone()));
        assert_eq!(device(&[("Name", None)]).unwrap().name, "Mine");
        assert_eq!(device(&[("Name", Some(Box::new(String::new())))]).unwrap().name, expected.address);
        assert!(!device(&[("Connected", None)]).unwrap().online);
        for missing in ["Address", "Modalias", "Paired"] {
            assert_eq!(device(&[(missing, None)]), None);
        }
        let mouse = Box::new("usb:v046DpB034d0011".to_string());
        assert_eq!(device(&[("Modalias", Some(mouse))]), None);
    }
}
