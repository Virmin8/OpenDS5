// SPDX-License-Identifier: AGPL-3.0-only
//! Everything that only exists on Windows. The main loop and the parsing
//! know nothing of Windows itself, so their tests run anywhere.

pub mod daemon;
#[cfg(windows)]
pub mod hid;
#[cfg(windows)]
pub mod io;
pub mod parse;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod service;
#[cfg(windows)]
pub mod system;
#[cfg(windows)]
pub mod tool;

#[cfg(test)]
mod tests;
