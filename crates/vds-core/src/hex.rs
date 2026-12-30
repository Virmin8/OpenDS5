// SPDX-License-Identifier: MIT
//! Hex text for logs.

pub fn byte(value: u8) -> String {
    format!("0x{value:02x}")
}

/// `aa bb cc`, ending in ` ...` when longer than `max`.
pub fn bytes(bytes: &[u8], max: usize) -> String {
    let mut text: Vec<_> = bytes.iter().take(max).map(|byte| format!("{byte:02x}")).collect();
    if bytes.len() > max {
        text.push("...".into());
    }
    text.join(" ")
}
