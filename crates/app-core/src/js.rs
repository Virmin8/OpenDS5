// SPDX-License-Identifier: AGPL-3.0-only
//! JavaScript's view of JSON values, for files and messages the earlier
//! versions of the app wrote.

use icu_collator::{Collator, CollatorBorrowed, options::CollatorOptions};
use serde_json::{Number, Value};
use std::cmp::Ordering;
use std::sync::OnceLock;

/// Largest integer a JavaScript number holds exactly.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// An integer, also when written as `5.0`.
pub fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value.as_f64().filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE).map(|n| n as i64)
    })
}

/// The number as JavaScript would write it back: `5.0` becomes `5`.
pub fn number(value: &Value) -> Option<Number> {
    match integer(value) {
        Some(integer) => Some(integer.into()),
        None => value.as_number().cloned(),
    }
}

/// `string.length`: UTF-16 units.
pub fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `String(value)`; `None` is `undefined`.
pub fn string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => {
            let item = |item: &Value| if item.is_null() { String::new() } else { string(Some(item)) };
            items.iter().map(item).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
        Some(value @ Value::Number(_)) => {
            number(value).map_or_else(String::new, |number| number.to_string())
        }
        Some(value) => value.to_string(),
    }
}

/// `a.localeCompare(b)`
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    static COLLATOR: OnceLock<CollatorBorrowed<'static>> = OnceLock::new();
    let collator = COLLATOR.get_or_init(|| {
        Collator::try_new(Default::default(), CollatorOptions::default()).expect("the built-in rules")
    });
    collator.compare(a, b)
}

/// `string.trim()`, which also trims a byte order mark.
pub fn trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// `string.slice(0, length)`, but never half of a surrogate pair.
pub fn truncate(text: &str, length: usize) -> &str {
    let mut units = 0;
    let end = text.char_indices().find(|(_, c)| {
        units += c.len_utf16();
        units > length
    });
    end.map_or(text, |(end, _)| &text[..end])
}

/// `Math.round`: halves go up.
pub fn round(number: f64) -> f64 {
    let floor = number.floor();
    if number - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// `Number(value)`; `None` when that is not a finite number.
pub fn to_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => Some(0.0),
        Value::Bool(value) => Some(f64::from(u8::from(*value))),
        Value::Number(number) => number.as_f64(),
        Value::Object(_) => None,
        value => {
            let text = string(Some(value));
            let text = trim(&text);
            let radix = |digits: &str, radix| u64::from_str_radix(digits, radix).ok().map(|n| n as f64);
            match text.get(..2).map(str::to_ascii_lowercase).as_deref() {
                _ if text.is_empty() => Some(0.0),
                Some("0x") => radix(&text[2..], 16),
                Some("0o") => radix(&text[2..], 8),
                Some("0b") => radix(&text[2..], 2),
                // Rust also reads "inf" and "nan".
                _ if text.contains(|c: char| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E')) => None,
                _ => text.parse().ok(),
            }
        }
    }
    .filter(|number| number.is_finite())
}
