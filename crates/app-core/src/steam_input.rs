// SPDX-License-Identifier: AGPL-3.0-only
//! Whether Steam Input takes the virtual controller over (Linux). Games that
//! support the DualSense then see two controllers, without triggers and
//! haptics.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

fn entries(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path())
}

/// vdsd's controllers are plugged into the kernel's virtual USB host.
fn is_virtual(hidraw: &Path) -> bool {
    let device = fs::canonicalize(hidraw.join("device")).unwrap_or_default();
    device.components().any(|part| {
        let number = part.as_os_str().to_str().and_then(|part| part.strip_prefix("vhci_hcd."));
        number.is_some_and(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn has_virtual_controller(proc: &Path, sys: &Path, dev: &Path) -> bool {
    let nodes: HashSet<PathBuf> = entries(&sys.join("class/hidraw"))
        .filter(|hidraw| is_virtual(hidraw))
        .filter_map(|hidraw| Some(dev.join(hidraw.file_name()?)))
        .collect();
    if nodes.is_empty() {
        return false;
    }
    let is_steam = |process: &PathBuf| {
        fs::read_to_string(process.join("comm")).is_ok_and(|name| name.trim() == "steam")
    };
    entries(proc).filter(is_steam)
        .flat_map(|process| entries(&process.join("fd")))
        .any(|file| fs::read_link(file).is_ok_and(|target| nodes.contains(&target)))
}

/// Steam's "PlayStation Controller Support", of the account used last.
fn playstation_support(home: &Path) -> Option<String> {
    let folders = [
        ".local/share/Steam/userdata",
        ".steam/steam/userdata",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam/userdata",
    ];
    let newest = folders.iter()
        .flat_map(|folder| entries(&home.join(folder)))
        .filter_map(|account| {
            let file = account.join("config/localconfig.vdf");
            Some((fs::metadata(&file).ok()?.modified().ok()?, file))
        })
        .max()?;
    let text = fs::read(newest.1).ok()?;
    let setting = String::from_utf8_lossy(&text).lines().find_map(|line| {
        let value = line.trim().strip_prefix("\"SteamController_PSSupport\"")?.trim_start();
        let value = value.strip_prefix('"')?.split('"').next()?;
        value.bytes().all(|b| b.is_ascii_digit()).then(|| value.to_owned())
    });
    // Without the setting it is 1: games that ask for it.
    Some(setting.unwrap_or_else(|| "1".into()))
}

/// Steam opens every controller to watch the PS button; only together with
/// the setting "Enabled" does it take over in all games.
pub fn takes_over(home: &Path, root: &Path) -> bool {
    playstation_support(home).as_deref() == Some("2")
        && has_virtual_controller(&root.join("proc"), &root.join("sys"), &root.join("dev"))
}
