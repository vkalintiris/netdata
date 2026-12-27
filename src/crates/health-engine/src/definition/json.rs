// SPDX-License-Identifier: GPL-3.0-or-later
//! A rule as JSON. Its hash is the identity of the rule in the database and in Cloud, so each byte is as in C.

use twox_hash::XxHash3_128;

use super::Definition;
use crate::expression::Expression;
use crate::number;

/// What only the page shows of a rule: its identity, and where it comes from.
#[derive(Debug, Clone, Copy)]
pub struct Origin<'a> {
    pub hash: [u8; 16],
    /// `stock`, `user` or `dyncfg`.
    pub kind: &'a str,
    pub source: &'a [u8],
}

/// The rules of one alert, as the configuration page shows them.
pub fn write_page<'a>(rules: impl Iterator<Item = (&'a Definition, Origin<'a>)>) -> Vec<u8> {
    write(rules.map(|(definition, origin)| (definition, Some(origin))))
}

fn write<'a>(rules: impl Iterator<Item = (&'a Definition, Option<Origin<'a>>)>) -> Vec<u8> {
    let mut rules = rules.peekable();
    let name = rules.peek().map_or(&b""[..], |(first, _)| &first.rule.name);
    let mut json = Json::default();
    json.begin(b'{');
    json.integer("format_version", 1);
    json.text("name", name);
    json.open("rules", b'[');
    for (definition, origin) in rules {
        json.comma();
        definition.rule(&mut json, origin);
    }
    json.close(b']');
    json.close(b'}');
    json.0
}

/// A UUID as text.
pub fn uuid(bytes: [u8; 16]) -> String {
    use std::fmt::Write as _;

    let mut text = String::with_capacity(36);
    for (i, byte) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        write!(text, "{byte:02x}").expect("a string takes all");
    }
    text
}

impl Definition {
    /// What the identity is computed from.
    pub fn json(&self) -> Vec<u8> {
        write(std::iter::once((self, None)))
    }

    fn rule(&self, json: &mut Json, origin: Option<Origin<'_>>) {
        json.begin(b'{');
        json.boolean("enabled", self.rule.enabled);
        json.text(
            "type",
            if self.rule.template {
                "template"
            } else {
                "instance"
            },
        );

        json.open("config", b'{');
        if let Some(origin) = origin {
            json.text("hash", uuid(origin.hash));
            json.text("source_type", origin.kind);
            json.text("source", origin.source);
        }
        json.open("match", b'{');
        json.text("on", &self.rule.on);
        json.text("host_labels", pattern(&self.rule.host_labels));
        json.text("instance_labels", pattern(&self.rule.chart_labels));
        json.close(b'}');
        json.text("summary", &self.rule.summary);
        json.text("info", &self.rule.info);
        json.text("type", &self.kind);
        json.text("component", &self.component);
        json.text("classification", &self.class);
        self.value(json);
        json.open("conditions", b'{');
        json.text("warning_condition", source(&self.rule.warning));
        json.text("critical_condition", source(&self.rule.critical));
        json.close(b'}');
        self.action(json);
        json.close(b'}');
        json.close(b'}');
    }

    fn value(&self, json: &mut Json) {
        json.open("value", b'{');
        json.open("database_lookup", b'{');
        json.integer("after", self.rule.after.into());
        json.integer("before", self.rule.before.into());
        json.text("time_group", self.lookup.group.name());
        json.text("time_group_condition", self.lookup.comparison.name());
        json.number("time_group_value", self.lookup.operand);
        if !self.lookup.condition.is_empty() {
            json.text("time_group_options", &self.lookup.condition);
        }
        json.text("dims_group", self.lookup.dimension_group.name());
        json.text("data_source", self.lookup.source.name());
        json.texts("options", self.lookup.options.without_overlapping().names());
        json.text("dimensions", &self.lookup.dimensions);
        json.close(b'}');
        json.text("calculation", source(&self.rule.calculation));
        json.text("units", &self.units);
        json.integer("update_every", self.rule.every.into());
        json.close(b'}');
    }

    fn action(&self, json: &mut Json) {
        json.open("action", b'{');
        json.texts(
            "options",
            self.rule
                .no_clear_notification
                .then_some("no-clear-notification")
                .into_iter(),
        );
        json.text("execute", &self.exec);
        json.text("recipient", &self.recipient);
        json.open("delay", b'{');
        json.integer("up", self.rule.delay.up.into());
        json.integer("down", self.rule.delay.down.into());
        json.integer("max", self.rule.delay.max.into());
        json.number("multiplier", self.rule.delay.multiplier.into());
        json.close(b'}');
        json.open("repeat", b'{');
        let repeat = self.rule.repeat;
        let seconds = |seconds: u32| {
            if self.custom_repeat {
                seconds.into()
            } else {
                0
            }
        };
        json.boolean("enabled", self.custom_repeat);
        json.integer("warning", seconds(repeat.warning));
        json.integer("critical", seconds(repeat.critical));
        json.close(b'}');
        json.close(b'}');
    }

    /// The bytes of a UUID, as `UUID_generate_from_hash()` makes it.
    pub fn hash(&self) -> [u8; 16] {
        let hash = XxHash3_128::oneshot(&self.json());
        // C copies two numbers from memory, the low one first.
        let mut uuid = [0; 16];
        uuid[..8].copy_from_slice(&(hash as u64).to_ne_bytes());
        uuid[8..].copy_from_slice(&((hash >> 64) as u64).to_ne_bytes());
        uuid[6] = uuid[6] & 0x0f | 0x40;
        uuid[8] = uuid[8] & 0x3f | 0x80;
        uuid
    }
}

fn pattern(labels: &[u8]) -> &[u8] {
    if labels.is_empty() { b"*" } else { labels }
}

fn source(expression: &Option<Expression>) -> &[u8] {
    expression.as_ref().map_or(b"", Expression::source)
}

/// JSON without spaces, as the buffers of C write it.
#[derive(Default)]
struct Json(Vec<u8>);

impl Json {
    fn begin(&mut self, bracket: u8) {
        self.0.push(bracket);
    }

    fn open(&mut self, key: &str, bracket: u8) {
        self.key(key);
        self.begin(bracket);
    }

    fn close(&mut self, bracket: u8) {
        self.0.push(bracket);
    }

    fn comma(&mut self) {
        if !matches!(self.0.last(), Some(b'{' | b'[')) {
            self.0.push(b',');
        }
    }

    fn key(&mut self, key: &str) {
        self.comma();
        self.string(key.as_bytes());
        self.0.push(b':');
    }

    fn string(&mut self, text: &[u8]) {
        self.0.push(b'"');
        for &c in text {
            match c {
                b'\n' => self.0.extend_from_slice(b"\\n"),
                b'\r' => self.0.extend_from_slice(b"\\r"),
                b'\t' => self.0.extend_from_slice(b"\\t"),
                0x08 => self.0.extend_from_slice(b"\\b"),
                0x0c => self.0.extend_from_slice(b"\\f"),
                0..b' ' => self.0.extend_from_slice(format!("\\u{c:04X}").as_bytes()),
                b'\\' | b'"' => self.0.extend_from_slice(&[b'\\', c]),
                _ => self.0.push(c),
            }
        }
        self.0.push(b'"');
    }

    fn text(&mut self, key: &str, text: impl AsRef<[u8]>) {
        self.key(key);
        self.string(text.as_ref());
    }

    fn texts(&mut self, key: &str, texts: impl Iterator<Item = &'static str>) {
        self.open(key, b'[');
        for text in texts {
            self.comma();
            self.string(text.as_bytes());
        }
        self.close(b']');
    }

    fn integer(&mut self, key: &str, number: i64) {
        self.key(key);
        self.0.extend_from_slice(number.to_string().as_bytes());
    }

    fn number(&mut self, key: &str, number: f64) {
        self.key(key);
        if number.is_finite() {
            number::print(&mut self.0, number);
        } else {
            self.0.extend_from_slice(b"null");
        }
    }

    fn boolean(&mut self, key: &str, value: bool) {
        self.key(key);
        self.0
            .extend_from_slice(if value { b"true" } else { b"false" });
    }
}
