// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! The vDS daemon.

#[cfg(target_os = "linux")]
pub mod linux;
pub mod options;
#[cfg(any(windows, test))]
pub mod windows;

/// Shown by --help and the `version` request.
pub const VERSION: &str = match option_env!("VDS_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};
