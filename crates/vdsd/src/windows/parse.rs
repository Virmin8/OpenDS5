// SPDX-License-Identifier: MIT
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! Reading what Windows and its tools say.

/// `aa:bb:cc:dd:ee:ff` when `text` starts with 12 hex digits.
fn address_at(text: &str) -> Option<String> {
    let digits = text.get(..12).filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
    Some(format_address(u64::from_str_radix(digits, 16).ok()?))
}

pub fn format_address(address: u64) -> String {
    let bytes = &address.to_be_bytes()[2..];
    bytes.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(":")
}

/// The number Windows uses for a normalized address.
pub fn address_value(address: &str) -> Option<u64> {
    let digits = address.replace(':', "");
    u64::from_str_radix(&digits, 16).ok().filter(|_| digits.len() == 12)
}

/// The Bluetooth address in a HID device's path, when it has one.
pub fn address_in_path(path: &str) -> Option<String> {
    let path = path.to_ascii_lowercase();
    address_at(&path[path.rfind("&0&")? + 3..])
}

/// The Bluetooth address in the instance ID of a HID device or one of its
/// parents.
pub fn address_in_instance(id: &str) -> Option<String> {
    let id = id.to_ascii_lowercase();
    // BTHENUM\<service>\7&1234abcd&0&aabbccddeeff_c00000000
    let instance = id.strip_prefix(r"bthenum\").and_then(|rest| rest.split_once('\\'));
    let named = instance.and_then(|(_, instance)| {
        let rest = &instance[instance.rfind("&0&")? + 3..];
        address_at(rest).filter(|_| rest[12..].starts_with("_c"))
    });
    named.or_else(|| {
        ["&c&", "dev_"].iter().find_map(|marker| {
            id.match_indices(marker).find_map(|(at, _)| address_at(&id[at + marker.len()..]))
        })
    })
}

/// The client port `usbip port` lists for a server's device.
pub fn usbip_port(output: &str, busid: &str) -> Option<u32> {
    let mut port = None;
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("Port ") {
            let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            port = rest[..digits].parse().ok();
        }
        // 1-1 must not match 1-10.
        let ours = line.split_once("127.0.0.1:3240/").is_some_and(|(_, rest)| {
            rest.strip_prefix(busid).is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()))
        });
        if ours && port.is_some() {
            return port;
        }
    }
    None
}

/// Whether HidHide's listing has `--<option> "<value>"`.
pub fn hidhide_lists(output: &str, option: &str, value: &str) -> bool {
    output.to_lowercase().contains(&format!("{option} \"{value}\"").to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDRESS: &str = "aa:bb:cc:dd:ee:0f";

    #[test]
    fn addresses() {
        assert_eq!(address_value(ADDRESS), Some(0xaabb_ccdd_ee0f));
        assert_eq!(format_address(0xaabb_ccdd_ee0f), ADDRESS);
        assert_eq!(address_value("aa:bb"), None);
        let path = r"\\?\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054c_PID&0ce6#9&1a2b3c&0&AABBCCDDEE0F#x";
        assert_eq!(address_in_path(path).as_deref(), Some(ADDRESS));
        let path = r"\\?\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c_pid&0ce6#9&1a2b3c&0&0000#x";
        assert_eq!(address_in_path(path), None);
        for id in [
            r"BTHENUM\{00001124-0000-1000-8000-00805F9B34FB}_VID&0002054C_PID&0CE6\8&3A&0&AABBCCDDEE0F_C00000000",
            r"BTHENUM\DEV_AABBCCDDEE0F\8&3A&0&BLUETOOTHDEVICE_AABBCCDDEE0F",
            r"X\Y&C&AABBCCDDEE0F",
        ] {
            assert_eq!(address_in_instance(id).as_deref(), Some(ADDRESS), "{id}");
        }
        assert_eq!(address_in_instance(r"USB\ROOT_HUB30\5&123&0&0"), None);
        assert_eq!(address_in_instance("dev_ääääääää"), None);
    }

    #[test]
    fn usbip_ports() {
        let output = "Imported USB devices\r\n====\r\n\
            Port 01: device in use at High Speed(480Mbps)\r\n         Sony : DualSense (054c:0ce6)\r\n\
            \x20          -> usbip://127.0.0.1:3240/1-10\r\n\
            Port 12: device in use at High Speed(480Mbps)\r\n\
            \x20          -> usbip://127.0.0.1:3240/1-1\r\n";
        assert_eq!(usbip_port(output, "1-1"), Some(12));
        assert_eq!(usbip_port(output, "1-10"), Some(1));
        assert_eq!(usbip_port(output, "1-2"), None);
    }

    #[test]
    fn hidhide_lists_devices() {
        let output = "--dev-hide \"HID\\{0001}\\9&A\"\r\n";
        assert!(hidhide_lists(output, "--dev-hide", r"hid\{0001}\9&a"));
        assert!(!hidhide_lists(output, "--dev-hide", r"hid\{0001}\9"));
    }
}
