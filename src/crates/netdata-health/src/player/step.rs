// SPDX-License-Identifier: GPL-3.0-or-later
//! A step of a scenario, which is a JSON object. What they do is in `tests/health-engine/README.md`.

use std::ffi::{CStr, CString};

use netdata_agent::play::Label;
use netdata_health_engine::Value;

use crate::entry::terminated;

/// It is right as the scenario says it: a mistake there stops the Agent.
#[derive(Clone)]
pub(super) struct Step {
    /// In `scenario.jsonl`.
    line: usize,
    value: Value,
}

impl Step {
    pub(super) fn new(line: usize, text: &[u8]) -> Self {
        let value = Value::parse(text);
        let Ok(value @ Value::Object(_)) = value else {
            panic!("scenario.jsonl:{line}: not a JSON object");
        };
        let step = Self { line, value };
        if step.member("do").is_none() {
            step.fail("it has no member 'do'");
        }
        step
    }

    pub(super) fn fail(&self, why: impl std::fmt::Display) -> ! {
        panic!("scenario.jsonl:{}: {why}", self.line)
    }

    /// A null is like nothing.
    pub(super) fn member(&self, key: &str) -> Option<&Value> {
        self.value.get(key).filter(|value| **value != Value::Null)
    }

    pub(super) fn text(&self, key: &str) -> Option<CString> {
        self.member(key).map(text_of)
    }

    pub(super) fn text_or(&self, key: &str, other: &CStr) -> CString {
        self.text(key).unwrap_or_else(|| other.into())
    }

    /// With the zero bytes in it.
    pub(super) fn bytes(&self, key: &str) -> Option<&[u8]> {
        self.member(key).map(|value| match value {
            Value::Text(text) => &text[..],
            _ => self.fail(format!("'{key}' is no text")),
        })
    }

    pub(super) fn integer(&self, key: &str, other: i64) -> i64 {
        self.member(key).map_or(other, integer_of)
    }

    pub(super) fn is(&self, key: &str) -> bool {
        self.integer(key, 0) != 0
    }

    /// Without the member too.
    pub(super) fn is_or_says_nothing(&self, key: &str) -> bool {
        self.integer(key, 1) != 0
    }

    pub(super) fn real(&self, key: &str) -> f64 {
        match self.member(key) {
            Some(Value::Double(number)) => *number,
            Some(other) => integer_of(other) as f64,
            None => 0.0,
        }
    }

    pub(super) fn list(&self, key: &str) -> &[Value] {
        match self.member(key) {
            Some(Value::List(list)) => list,
            _ => &[],
        }
    }

    /// The steps, or what else are objects, in a list.
    pub(super) fn steps(&self, key: &str) -> Vec<Self> {
        let of = |value: &Value| Self {
            line: self.line,
            value: value.clone(),
        };
        self.list(key).iter().map(of).collect()
    }

    /// The members of an object in it.
    pub(super) fn members(&self, key: &str) -> impl Iterator<Item = (&[u8], &Value)> {
        self.member(key).into_iter().flat_map(Value::members)
    }

    pub(super) fn labels(&self) -> Labels {
        let of = |(name, value): (&[u8], &Value)| (terminated(name), text_of(value));
        Labels(self.members("labels").map(of).collect())
    }

    /// The JSON of a member as json-c wrote it.
    pub(super) fn json(&self, key: &str) -> Option<Vec<u8>> {
        self.member(key).map(json_of)
    }

    pub(super) fn whole_json(&self) -> Vec<u8> {
        json_of(&self.value)
    }
}

pub(super) struct Labels(Vec<(CString, CString)>);

impl Labels {
    pub(super) fn get(&self) -> Vec<Label<'_>> {
        let labels = self.0.iter();
        labels
            .map(|(name, value)| (name.as_c_str(), value.as_c_str()))
            .collect()
    }
}

pub(super) fn text_of(value: &Value) -> CString {
    terminated(&value.scalar_text().unwrap_or_else(|| json_of(value)))
}

pub(super) fn integer_of(value: &Value) -> i64 {
    match value {
        Value::Boolean(value) => (*value).into(),
        Value::Integer(number) => *number,
        Value::Large(_) => i64::MAX,
        Value::Double(number) => *number as i64,
        Value::Text(text) => {
            let text = str::from_utf8(text).ok();
            text.and_then(|text| text.trim().parse().ok()).unwrap_or(0)
        }
        Value::Null | Value::List(_) | Value::Object(_) => 0,
    }
}

fn json_of(value: &Value) -> Vec<u8> {
    let mut json = Vec::new();
    write_json(&mut json, value);
    json
}

/// As json-c, without spaces.
fn write_json(to: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => to.extend(b"null"),
        Value::Boolean(value) => to.extend(value.to_string().as_bytes()),
        Value::Integer(number) => to.extend(number.to_string().as_bytes()),
        Value::Large(number) => to.extend(number.to_string().as_bytes()),
        Value::Double(number) => to.extend(double(*number).as_bytes()),
        Value::Text(text) => write_text(to, text),
        Value::List(list) => {
            to.push(b'[');
            for (at, value) in list.iter().enumerate() {
                if at > 0 {
                    to.push(b',');
                }
                write_json(to, value);
            }
            to.push(b']');
        }
        Value::Object(_) => {
            to.push(b'{');
            for (at, (key, value)) in value.members().enumerate() {
                if at > 0 {
                    to.push(b',');
                }
                write_text(to, key);
                to.push(b':');
                write_json(to, value);
            }
            to.push(b'}');
        }
    }
}

fn write_text(to: &mut Vec<u8>, text: &[u8]) {
    to.push(b'"');
    for &byte in text {
        match byte {
            b'\n' => to.extend(b"\\n"),
            b'\r' => to.extend(b"\\r"),
            b'\t' => to.extend(b"\\t"),
            0x08 => to.extend(b"\\b"),
            0x0c => to.extend(b"\\f"),
            b'"' | b'\\' | b'/' => to.extend([b'\\', byte]),
            0..b' ' => to.extend(format!("\\u{byte:04x}").as_bytes()),
            _ => to.push(byte),
        }
    }
    to.push(b'"');
}

/// json-c keeps the text of a number, and Python wrote it.
fn double(number: f64) -> String {
    if number.is_nan() {
        return "NaN".into();
    }
    if number.is_infinite() {
        return if number > 0.0 {
            "Infinity"
        } else {
            "-Infinity"
        }
        .into();
    }
    let text = format!("{number:e}");
    let (digits, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    if number == 0.0 || (-4..16).contains(&exponent) {
        let text = number.to_string();
        return if text.contains('.') {
            text
        } else {
            text + ".0"
        };
    }
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{digits}e{sign}{:02}", exponent.unsigned_abs())
}
