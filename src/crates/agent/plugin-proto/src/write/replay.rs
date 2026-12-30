// SPDX-License-Identifier: GPL-3.0-or-later
//! The answer of a child to a request for history, byte for byte as `stream-replication-sender.c` writes it.

use nd_base::SnFlags;

use super::{Encodings, SetValue, Value, head, sn_flags, spaced, value};
use crate::number::Encoding;

/// How the parent wants it, by its capabilities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayFormat {
    /// `SLOTS`: charts and dimensions have a number too.
    pub slots: bool,
    /// `IEEE754`: numbers in base64, else decimal.
    pub ieee754: bool,
    /// `INTERPOLATED`: only then it knows the anomaly bit.
    pub anomaly_bit: bool,
}

/// The contents of a `REND`: what the child has, the range it answered for and its clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayEndLine {
    pub update_every: i64,
    pub first_entry: i64,
    pub last_entry: i64,
    /// Live samples of the chart follow.
    pub start_streaming: bool,
    pub after: i64,
    pub before: i64,
    pub now: i64,
}

/// Writes one answer: [`Self::begin_chart`]; for each point in time [`Self::begin_point`] and its [`Self::set`]; if live
/// samples follow, [`Self::dimension_state`] and [`Self::chart_state`]; [`Self::end`].
#[derive(Debug)]
pub struct ReplayWriter {
    text: Vec<u8>,
    format: ReplayFormat,
    encodings: Encodings,
}

impl ReplayWriter {
    pub fn new(format: ReplayFormat) -> Self {
        // unlike live samples, which fall back to hex for integers
        let number = if format.ieee754 {
            Encoding::Base64
        } else {
            Encoding::Decimal
        };
        Self {
            text: Vec::new(),
            format,
            encodings: Encodings {
                integers: number,
                doubles: number,
            },
        }
    }

    /// What was written so far.
    pub fn text(&self) -> &[u8] {
        &self.text
    }
    pub fn into_text(self) -> Vec<u8> {
        self.text
    }

    fn head(&mut self, keyword: &str, slot: u32, id: &[u8], quote: u8) {
        let slot = self.format.slots.then_some(slot);
        head(&mut self.text, keyword, self.encodings, slot, id, quote);
    }
    fn word(&mut self, word: Value<'_>) {
        spaced(&mut self.text, self.encodings, word);
    }
    fn end_line(&mut self) {
        self.text.push(b'\n');
    }

    /// The `RBEGIN` that names the chart.
    pub fn begin_chart(&mut self, slot: u32, chart: &[u8]) {
        self.head("RBEGIN", slot, chart, b'\'');
        self.end_line();
    }

    /// The `RBEGIN` of one point in time.
    pub fn begin_point(&mut self, slot: u32, start: i64, end: i64, now: i64) {
        self.head("RBEGIN", slot, b"", b'\'');
        for time in [start, end, now] {
            self.word(Value::Unsigned(time as u64));
        }
        self.end_line();
    }

    /// `RSET`.
    pub fn set(&mut self, slot: u32, dimension: &[u8], stored: f64, flags: SnFlags) {
        self.head("RSET", slot, dimension, b'"');
        self.word(Value::Double(stored));
        self.text.push(b' ');
        sn_flags(&mut self.text, flags, self.format.anomaly_bit);
        self.end_line();
    }

    /// `RDSTATE`.
    pub fn dimension_state(
        &mut self,
        slot: u32,
        dimension: &[u8],
        last_collected_ut: u64,
        last_collected: SetValue,
        last_calculated: f64,
        last_stored: f64,
    ) {
        self.head("RDSTATE", slot, dimension, b'\'');
        self.word(Value::Unsigned(last_collected_ut));
        self.word(match last_collected {
            SetValue::Int(n) => Value::Signed(n),
            SetValue::Float(n) => Value::Double(n),
        });
        self.word(Value::Double(last_calculated));
        self.word(Value::Double(last_stored));
        self.end_line();
    }

    /// `RSSTATE`.
    pub fn chart_state(&mut self, last_collected_ut: u64, last_updated_ut: u64) {
        self.text.extend_from_slice(b"RSSTATE");
        self.word(Value::Unsigned(last_collected_ut));
        self.word(Value::Unsigned(last_updated_ut));
        self.end_line();
    }

    /// `REND`.
    pub fn end(&mut self, end: &ReplayEndLine) {
        self.text.extend_from_slice(b"REND");
        self.word(Value::Signed(end.update_every));
        self.word(Value::Unsigned(end.first_entry as u64));
        self.word(Value::Unsigned(end.last_entry as u64));
        // two spaces after "true", so that both have the same width
        self.text.extend_from_slice(if end.start_streaming {
            b" true  "
        } else {
            b" false "
        });
        let after = Value::Unsigned(end.after as u64);
        value(&mut self.text, self.encodings, after);
        self.word(Value::Unsigned(end.before as u64));
        self.word(Value::Unsigned(end.now as u64));
        self.end_line();
    }

    /// The whole answer for a chart that the child does not have, so that the parent does not wait for it.
    pub fn unknown_chart(&mut self, chart: &[u8], now: i64) {
        self.begin_chart(0, chart);
        self.end(&ReplayEndLine {
            start_streaming: true,
            now,
            ..ReplayEndLine::default()
        });
    }
}
