// SPDX-License-Identifier: AGPL-3.0-only
//! "Larger Audio Blocks": PipeWire's usual blocks for the controller, for
//! computers where OpenDS5's smaller ones crackle.

use crate::settings_store::write_file;
use crate::{Result, command};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const RESTART_TIMEOUT: Duration = Duration::from_secs(15);
const CONFIG: &str = r#"# Written by OpenDS5 (Audio > Larger Audio Blocks). Gives controller audio
# PipeWire's usual block size instead of OpenDS5's low-latency one, for PCs
# where the small blocks crackle. Turn the switch off, or delete this file
# and restart PipeWire, to undo.
monitor.alsa.rules = [
  {
    matches = [
      { node.name = "~alsa_output.usb-Sony_Interactive_Entertainment_DualSense.*" }
    ]
    actions = {
      update-props = {
        node.latency = "256/48000"
        api.alsa.period-size = 256
        api.alsa.period-num = 3
      }
    }
  }
]
"#;

/// A file for WirePlumber. The README describes the same one, so a copy made
/// by hand also counts.
pub fn path(config_home: &Path) -> PathBuf {
    config_home.join("wireplumber/wireplumber.conf.d/99-opends5-latency.conf")
}

pub fn restart_pipewire() -> Result<()> {
    let mut restart = command::program("systemctl");
    restart.args(["--user", "restart", "wireplumber", "pipewire", "pipewire-pulse"]);
    command::text(&mut restart, RESTART_TIMEOUT).map(drop)
}

/// Returns whether they are on now.
pub fn set(file: &Path, enabled: bool, restart: impl FnOnce() -> Result<()>) -> Result<bool> {
    if file.exists() == enabled {
        return Ok(enabled);
    }
    if enabled {
        fs::create_dir_all(file.parent().ok_or("no folder")?)?;
        write_file(file, CONFIG.as_bytes())?;
    } else {
        fs::remove_file(file)?;
    }
    restart()?;
    Ok(enabled)
}
