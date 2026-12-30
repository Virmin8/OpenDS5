// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Jihong Min <hurryman2212@gmail.com>
//! vdsd without the hardware: config, control protocol, companion commands.

pub mod bridge;
pub mod companion;
pub mod config;
pub mod control;
pub mod ctl;
pub mod hex;
pub mod input;
pub mod jsonl;
pub mod log;

use std::fmt;

/// An error whose text is shown to the user or sent in a control reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn err<T>(text: impl Into<String>) -> Result<T> {
    Err(Error(text.into()))
}
