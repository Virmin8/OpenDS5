// SPDX-License-Identifier: MIT
//! The small JSON subset of the config database and control socket: flat
//! objects holding strings and arrays of unsigned integers.

use crate::{Result, err};
use std::fmt::Write;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    String(String),
    Array(Vec<u32>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub key: String,
    pub value: Value,
}

struct Parser<'a> {
    text: &'a [u8],
    offset: usize,
    context: &'a str,
}

fn suffix(context: &str) -> String {
    if context.is_empty() { String::new() } else { format!(" in {context}") }
}

impl Parser<'_> {
    fn fail<T>(&self, text: &str) -> Result<T> {
        err(format!("{text}{}", suffix(self.context)))
    }

    /// The next byte that is not whitespace, without consuming it.
    fn peek(&mut self) -> Option<u8> {
        while matches!(self.text.get(self.offset), Some(b' ' | b'\t'..=b'\r')) {
            self.offset += 1;
        }
        self.text.get(self.offset).copied()
    }

    fn eat(&mut self, expected: u8) -> bool {
        let found = self.peek() == Some(expected);
        self.offset += usize::from(found);
        found
    }

    fn require(&mut self, expected: u8) -> Result<()> {
        if self.eat(expected) { Ok(()) } else { self.fail("invalid JSON object") }
    }

    fn string(&mut self) -> Result<String> {
        if !self.eat(b'"') {
            return self.fail("expected JSON string");
        }
        let mut value = Vec::new();
        while let Some(&byte) = self.text.get(self.offset) {
            self.offset += 1;
            match byte {
                // The input is UTF-8 and only ASCII bytes are replaced.
                b'"' => return Ok(String::from_utf8(value).expect("valid UTF-8")),
                b'\\' => value.push(self.escape()?),
                0..0x20 => return self.fail("invalid control character in JSON string"),
                _ => value.push(byte),
            }
        }
        self.fail("unterminated JSON string")
    }

    fn escape(&mut self) -> Result<u8> {
        let Some(&escape) = self.text.get(self.offset) else {
            return self.fail("unterminated JSON escape");
        };
        self.offset += 1;
        Ok(match escape {
            b'"' | b'\\' | b'/' => escape,
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'u' => {
                let Some(digits) = self.text.get(self.offset..self.offset + 4) else {
                    return self.fail("unterminated JSON unicode escape");
                };
                self.offset += 4;
                let mut code = 0;
                for digit in digits {
                    let Some(digit) = (*digit as char).to_digit(16) else {
                        return self.fail("invalid JSON unicode escape");
                    };
                    code = code << 4 | digit;
                }
                if code > 0x7f {
                    return self.fail("unsupported JSON unicode escape");
                }
                code as u8
            }
            _ => return self.fail("unsupported JSON escape"),
        })
    }

    fn unsigned(&mut self) -> Result<u32> {
        self.peek();
        let digits = self.text[self.offset..].iter().take_while(|b| b.is_ascii_digit());
        let mut value = Some(0u32);
        let mut count = 0;
        for digit in digits {
            count += 1;
            value = value
                .and_then(|value| value.checked_mul(10))
                .and_then(|value| value.checked_add(u32::from(digit - b'0')));
        }
        self.offset += count;
        match value {
            _ if count == 0 => self.fail("expected JSON unsigned integer"),
            None => self.fail("JSON unsigned integer overflow"),
            Some(value) => Ok(value),
        }
    }

    fn array(&mut self) -> Result<Vec<u32>> {
        let mut values = Vec::new();
        if self.eat(b']') {
            return Ok(values);
        }
        loop {
            values.push(self.unsigned()?);
            match self.peek() {
                None => return self.fail("unterminated JSON array"),
                Some(b']') => {
                    self.offset += 1;
                    return Ok(values);
                }
                Some(b',') => self.offset += 1,
                Some(_) => return self.fail("expected JSON array separator"),
            }
        }
    }

    fn value(&mut self) -> Result<Value> {
        match self.peek() {
            None => self.fail("missing JSON value"),
            Some(b'"') => self.string().map(Value::String),
            Some(b'[') => {
                self.offset += 1;
                self.array().map(Value::Array)
            }
            Some(_) => self.fail("unsupported JSON value"),
        }
    }

    fn end(&mut self) -> Result<()> {
        if self.peek().is_some() { self.fail("trailing data after JSON object") } else { Ok(()) }
    }
}

pub fn parse_object(text: &str, context: &str) -> Result<Vec<Field>> {
    let mut parser = Parser { text: text.as_bytes(), offset: 0, context };
    let mut fields = Vec::new();
    parser.require(b'{')?;
    if parser.eat(b'}') {
        parser.end()?;
        return Ok(fields);
    }
    loop {
        let key = parser.string()?;
        parser.require(b':')?;
        fields.push(Field { key, value: parser.value()? });
        match parser.peek() {
            None => return parser.fail("unterminated JSON object"),
            Some(b'}') => {
                parser.offset += 1;
                parser.end()?;
                return Ok(fields);
            }
            Some(b',') => parser.offset += 1,
            Some(_) => return parser.fail("expected JSON field separator"),
        }
    }
}

pub fn find<'a>(fields: &'a [Field], key: &str) -> Option<&'a Value> {
    fields.iter().find(|field| field.key == key).map(|field| &field.value)
}

fn require<'a>(fields: &'a [Field], key: &str, context: &str) -> Result<&'a Value> {
    let mut matches = fields.iter().filter(|field| field.key == key);
    match (matches.next(), matches.next()) {
        (Some(field), None) => Ok(&field.value),
        (None, _) => err(format!("missing JSON field{}: {key}", suffix(context))),
        _ => err(format!("duplicate JSON field{}: {key}", suffix(context))),
    }
}

pub fn require_string<'a>(fields: &'a [Field], key: &str, context: &str) -> Result<&'a str> {
    match require(fields, key, context)? {
        Value::String(value) => Ok(value),
        Value::Array(_) => err(format!("JSON field must be a string{}: {key}", suffix(context))),
    }
}

pub fn require_array<'a>(fields: &'a [Field], key: &str, context: &str) -> Result<&'a [u32]> {
    match require(fields, key, context)? {
        Value::Array(value) => Ok(value),
        Value::String(_) => err(format!("JSON field must be an array{}: {key}", suffix(context))),
    }
}

pub fn reject_unknown(fields: &[Field], expected: &[&str], context: &str) -> Result<()> {
    match fields.iter().find(|field| !expected.contains(&field.key.as_str())) {
        Some(field) => err(format!("unknown JSON field{}: {}", suffix(context), field.key)),
        None => Ok(()),
    }
}

pub fn quote(value: &str) -> String {
    let mut text = String::with_capacity(value.len() + 2);
    text.push('"');
    for ch in value.chars() {
        match ch {
            '"' => text.push_str("\\\""),
            '\\' => text.push_str("\\\\"),
            '\u{8}' => text.push_str("\\b"),
            '\u{c}' => text.push_str("\\f"),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            '\0'..' ' => write!(text, "\\u{:04x}", ch as u32).unwrap(),
            _ => text.push(ch),
        }
    }
    text.push('"');
    text
}

/// Builds one `{...}\n` line.
pub struct Object(String);

impl Default for Object {
    fn default() -> Self {
        Self("{".into())
    }
}

impl Object {
    pub fn raw(mut self, key: &str, value: impl std::fmt::Display) -> Self {
        let comma = if self.0.len() > 1 { "," } else { "" };
        write!(self.0, "{comma}\"{key}\":{value}").unwrap();
        self
    }
    pub fn bool(self, key: &str, value: bool) -> Self {
        self.raw(key, value)
    }
    pub fn string(self, key: &str, value: &str) -> Self {
        self.raw(key, quote(value))
    }
    pub fn array<T: std::fmt::Display>(self, key: &str, values: impl IntoIterator<Item = T>) -> Self {
        let values: Vec<_> = values.into_iter().map(|value| value.to_string()).collect();
        self.raw(key, format_args!("[{}]", values.join(",")))
    }
    pub fn finish(mut self) -> String {
        self.0.push('}');
        self.0
    }
    pub fn line(self) -> String {
        self.finish() + "\n"
    }
}
