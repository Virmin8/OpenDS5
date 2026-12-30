// SPDX-License-Identifier: AGPL-3.0-only
//! The programs running now, and which of them could be games.

use serde::Serialize;
use std::collections::{BTreeSet, HashSet};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Process {
    /// Linux: the kernel's name, cut at 15 characters. Windows: the file name.
    pub name: String,
    /// The program's file name as it was started, in lowercase. Linux only.
    pub started_as: Option<String>,
    pub path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Proton,
    GamePath,
    Other,
}

/// A program the user could make a profile for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Candidate {
    pub name: String,
    pub kind: Kind,
}

/// Which programs to offer. Entries ending in `*` are beginnings of names.
struct Rules {
    never: &'static [&'static str],
    game_paths: &'static [&'static str],
    system_paths: &'static [&'static str],
    /// Everyday programs, not offered as "other".
    everyday: &'static [&'static str],
}

const LINUX: Rules = Rules {
    never: &[
        "wineserver", "services.exe", "svchost.exe", "explorer.exe", "winedevice.exe",
        "plugplay.exe", "rpcss.exe", "tabtip.exe", "steam.exe", "steamwebhelper.exe", "wine",
        "wine64", "wine-preloader", "wine64-preloader", "start.exe", "conhost.exe",
        "crashhandler.exe", "iscriptevaluator.exe", "upplayservice.exe", "easyanticheat*",
        "battleye*",
    ],
    game_paths: &["steamapps/common", "/games/", "heroic", "lutris", "bottles"],
    system_paths: &[],
    everyday: &[
        "bash", "zsh", "sh", "wireplumber", "xwayland", "firefox", "chrome", "chromium",
        "electron", "ds5-bridge", "ds5-bridge-companion", "systemd*", "dbus*", "pipewire*",
    ],
};

const WINDOWS: Rules = Rules {
    never: &[
        "steam.exe", "steamwebhelper.exe", "steamservice.exe", "gameoverlayui.exe",
        "gameoverlayui64.exe", "epicgameslauncher.exe", "epicwebhelper.exe", "galaxyclient.exe",
        "galaxyclient helper.exe", "heroic.exe", "eadesktop.exe", "eabackgroundservice.exe",
        "ubisoftconnect.exe", "upc.exe", "battle.net.exe", "agent.exe", "opends5.exe",
        "ds5-bridge.exe", "vdsd.exe", "audiohelper.exe", "explorer.exe", "conhost.exe",
        "crashhandler.exe", "unitycrashhandler64.exe", "unitycrashhandler32.exe",
        "easyanticheat*", "battleye*", "beservice*", "crashreport*",
    ],
    game_paths: &[
        r"\steamapps\common\", r"\epic games\", r"\gog galaxy\games\", r"\heroic\",
        r"\xboxgames\", r"\games\",
    ],
    system_paths: &[
        r"\windows\", r"\windowsapps\microsoft.", r"\microsoft\", r"\nvidia corporation\", r"\amd\",
    ],
    everyday: &[
        "chrome.exe", "msedge.exe", "firefox.exe", "discord.exe", "spotify.exe", "code.exe",
        "powershell.exe", "pwsh.exe", "cmd.exe", "windowsterminal.exe", "openconsole.exe",
    ],
};

const MAX_OTHER: usize = 30;

fn listed(name: &str, list: &[&str]) -> bool {
    list.iter().any(|entry| match entry.strip_suffix('*') {
        Some(start) => name.starts_with(start),
        None => name == *entry,
    })
}

/// The last part of a Linux or Windows path, in lowercase.
fn file_name(path: &str) -> String {
    let path = path.trim_end_matches(['/', '\\']);
    path.rsplit(['/', '\\']).next().unwrap_or_default().to_lowercase()
}

/// Programs from game folders; without any, other programs of the user.
/// `windows` tells which system the processes are from.
pub fn candidates(processes: &[Process], windows: bool) -> Vec<Candidate> {
    let rules = if windows { &WINDOWS } else { &LINUX };
    let (mut proton, mut games, mut others) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for process in processes {
        let started_as = process.started_as.as_ref().filter(|name| !name.is_empty());
        let name = file_name(started_as.unwrap_or(&process.name));
        if name.is_empty() || listed(&name, rules.never) {
            continue;
        }
        let path = process.path.as_ref().map(|path| path.to_lowercase()).unwrap_or_default();
        let within = |folders: &[&str]| folders.iter().any(|folder| path.contains(folder));
        // Without this it is the kernel's or belongs to someone else.
        let users = if windows { !path.is_empty() } else { started_as.is_some() };
        if !windows && name.ends_with(".exe") {
            proton.insert(name);
        } else if within(rules.game_paths) {
            games.insert(name);
        } else if users && !within(rules.system_paths) && !listed(&name, rules.everyday) {
            others.insert(name);
        }
    }
    if proton.is_empty() && games.is_empty() {
        let others = others.into_iter().take(MAX_OTHER);
        return others.map(|name| Candidate { name, kind: Kind::Other }).collect();
    }
    let proton = proton.into_iter().map(|name| Candidate { name, kind: Kind::Proton });
    proton.chain(games.into_iter().map(|name| Candidate { name, kind: Kind::GamePath })).collect()
}

/// Every name the processes go by, in lowercase.
pub fn names(processes: Vec<Process>) -> HashSet<String> {
    let names = processes.into_iter().flat_map(|process| {
        [Some(process.name.to_lowercase()), process.started_as]
    });
    names.flatten().filter(|name| !name.is_empty()).collect()
}

#[cfg(windows)]
pub use crate::windows::programs::running;

/// `with_path` also finds out where each program is, which takes longer.
#[cfg(target_os = "linux")]
pub fn running(with_path: bool) -> Vec<Process> {
    let folders = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let processes = folders.filter_map(|entry| {
        let folder = entry.path();
        entry.file_name().to_str()?.parse::<u32>().ok()?;
        // Processes that end meanwhile are left out.
        let read = |file: &str| {
            let text = std::fs::read(folder.join(file)).ok()?;
            Some(String::from_utf8_lossy(&text).into_owned())
        };
        let started_as = read("cmdline")?.split('\0').next()
            .filter(|program| !program.is_empty())
            .map(file_name);
        let path = with_path.then(|| std::fs::read_link(folder.join("exe")).ok()).flatten();
        Some(Process {
            name: read("comm")?.trim().into(),
            started_as,
            path: path.map(|path| path.to_string_lossy().into_owned()),
        })
    });
    processes.collect()
}
