// SPDX-License-Identifier: GPL-3.0-or-later
//! The text of replication: the parent asks for a time range of a chart, the child answers with its history.
//!
//! Parent to child: [`Request`]. Child to parent: [`ResponseWriter`] writes, [`Line`] reads. After its chart
//! definition a child also sends [`ChartDefinitionEnd`].

use nd_base::{SnFlags, StorageNumber};
use nd_text::number::{
    NumberEncoding, print_f64_encoded, print_i64_encoded, print_u64_encoded, str2ll_encoded,
    str2ndd_encoded, str2uint64, str2ull_encoded,
};
use nd_text::split::Words;

use crate::capabilities::Capabilities;

/// The flags of a point that was never collected.
pub const EMPTY_SLOT: SnFlags = SnFlags(StorageNumber::EMPTY.0);

/// `REPLAY_CHART`: the parent wants the points after `after` up to `before`, both 0 for none, and says whether the
/// child is to stream live data when it has answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub chart_id: String,
    pub start_streaming: bool,
    pub after: i64,
    pub before: i64,
}

/// A `REPLAY_CHART` line that is not understood.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("not a REPLAY_CHART command")]
    OtherCommand,
    #[error("REPLAY_CHART command is incomplete")]
    Incomplete,
}

/// A request with its doubts. C logs them and serves the request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedRequest {
    pub request: Request,
    /// The word was neither `true` nor `false`; it counts as `false`.
    pub bad_boolean: bool,
}

/// The boolean of replication lines: only the exact words count (`stream_parse_enable_streaming`).
fn parse_boolean(word: &str) -> Option<bool> {
    match word {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

impl Request {
    /// The line, with its newline (`send_replay_chart_cmd`).
    pub fn render(&self) -> String {
        format!(
            "REPLAY_CHART \"{}\" \"{}\" {} {}\n",
            self.chart_id, self.start_streaming, self.after as u64, self.before as u64
        )
    }

    /// Reads a line as the child does (`stream-sender-execute.c`). Unless both times are plain decimal numbers, both
    /// are 0.
    pub fn parse(line: &str) -> Result<ParsedRequest, RequestError> {
        // words are cut at ASCII bytes only, so each stays UTF-8
        let words: Vec<&str> = Words::whitespace(line.as_bytes())
            .map(|w| std::str::from_utf8(w).unwrap_or_default())
            .collect();
        if words.first().is_none_or(|w| *w != "REPLAY_CHART") {
            return Err(RequestError::OtherCommand);
        }
        let [_, chart_id, start_streaming, after, before, ..] = words.as_slice() else {
            return Err(RequestError::Incomplete);
        };
        let endpoint = |word: &str| {
            word.starts_with(|c: char| c.is_ascii_digit())
                .then(|| word.parse::<i64>().ok())
                .flatten()
        };
        let (after, before) = endpoint(after).zip(endpoint(before)).unwrap_or((0, 0));
        let boolean = parse_boolean(start_streaming);
        Ok(ParsedRequest {
            request: Request {
                chart_id: chart_id.to_string(),
                start_streaming: boolean.unwrap_or(false),
                after,
                before,
            },
            bad_boolean: boolean.is_none(),
        })
    }
}

/// `CHART_DEFINITION_END`: what the child has of a chart, and its clock. Always decimal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChartDefinitionEnd {
    pub first_entry: i64,
    pub last_entry: i64,
    pub wall_clock: i64,
}

impl ChartDefinitionEnd {
    pub fn render(&self) -> String {
        format!(
            "CHART_DEFINITION_END {} {} {}\n",
            self.first_entry as u64, self.last_entry as u64, self.wall_clock as u64
        )
    }

    /// Reads the words of the line. `now` stands in for a missing clock.
    pub fn parse(words: &[&str], now: i64) -> Self {
        let number = |i: usize| {
            words
                .get(i)
                .filter(|w| !w.is_empty())
                .map(|w| str2uint64(w.as_bytes()).0 as i64)
        };
        Self {
            first_entry: number(1).unwrap_or(0),
            last_entry: number(2).unwrap_or(0),
            wall_clock: number(3).unwrap_or(now),
        }
    }
}

/// The last collected value of a dimension, an integer unless the dimension is a float one and the peer takes float
/// baselines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Collected {
    Integer(i64),
    Float(f64),
}

/// The end of a response: the child's retention, the range it answered for and its clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResponseEnd {
    pub update_every: i64,
    pub db_first_entry: i64,
    pub db_last_entry: i64,
    /// The child now streams live data for the chart.
    pub start_streaming: bool,
    pub after: i64,
    pub before: i64,
    pub wall_clock: i64,
}

/// Writes the child's answer to a request (`stream-replication-sender.c`).
///
/// An answer is [`Self::begin_chart`], then for each point in time [`Self::begin_point`] and its
/// [`Self::set`] lines, then when streaming starts the [`Self::dimension_state`] and [`Self::chart_state`] lines,
/// and [`Self::end`].
///
/// A slot is written only when the peer has [`Capabilities::SLOTS`].
pub struct ResponseWriter {
    text: String,
    slots: bool,
    encoding: NumberEncoding,
    anomaly_bit: bool,
    /// Where numbers are printed before they join the text.
    number: Vec<u8>,
}

impl ResponseWriter {
    pub fn new(capabilities: Capabilities) -> Self {
        Self {
            text: String::new(),
            slots: capabilities.contains(Capabilities::SLOTS),
            encoding: if capabilities.contains(Capabilities::IEEE754) {
                NumberEncoding::Base64
            } else {
                NumberEncoding::Decimal
            },
            anomaly_bit: capabilities.contains(Capabilities::INTERPOLATED),
            number: Vec::new(),
        }
    }

    /// What was written so far. Its length is what C compares with the send buffer limits.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn into_text(self) -> String {
        self.text
    }

    fn print(&mut self, print: impl FnOnce(&mut Vec<u8>, NumberEncoding)) {
        self.number.clear();
        print(&mut self.number, self.encoding);
        // the printers write ASCII only
        self.text
            .push_str(std::str::from_utf8(&self.number).unwrap_or_default());
    }

    fn u64(&mut self, value: u64) {
        self.print(|out, encoding| print_u64_encoded(out, encoding, value));
    }

    fn i64(&mut self, value: i64) {
        self.print(|out, encoding| print_i64_encoded(out, encoding, value));
    }

    fn keyword(&mut self, keyword: &str, slot: u32) {
        self.text.push_str(keyword);
        if self.slots {
            self.text.push_str(" SLOT:");
            self.u64(u64::from(slot));
        }
    }

    fn word_u64(&mut self, value: u64) {
        self.text.push(' ');
        self.u64(value);
    }

    fn word_f64(&mut self, value: f64) {
        self.text.push(' ');
        self.print(|out, encoding| print_f64_encoded(out, encoding, value));
    }

    fn quoted(&mut self, quote: char, id: &str) {
        self.text.push(' ');
        self.text.push(quote);
        self.text.push_str(id);
        self.text.push(quote);
    }

    pub fn begin_chart(&mut self, slot: u32, chart_id: &str) {
        self.keyword("RBEGIN", slot);
        self.quoted('\'', chart_id);
        self.text.push('\n');
    }

    pub fn begin_point(&mut self, slot: u32, start: i64, end: i64, wall_clock: i64) {
        self.keyword("RBEGIN", slot);
        self.text.push_str(" ''");
        self.word_u64(start as u64);
        self.word_u64(end as u64);
        self.word_u64(wall_clock as u64);
        self.text.push('\n');
    }

    pub fn set(&mut self, slot: u32, dimension_id: &str, value: f64, flags: SnFlags) {
        self.keyword("RSET", slot);
        self.quoted('"', dimension_id);
        self.word_f64(value);
        self.text.push(' ');
        if flags == EMPTY_SLOT {
            self.text.push('E');
        } else {
            let anomaly = self.anomaly_bit && flags.contains(SnFlags::NOT_ANOMALOUS);
            let reset = flags.contains(SnFlags::RESET);
            if anomaly {
                self.text.push('A');
            }
            if reset {
                self.text.push('R');
            }
            if !anomaly && !reset {
                self.text.push_str("''");
            }
        }
        self.text.push('\n');
    }

    pub fn dimension_state(
        &mut self,
        slot: u32,
        dimension_id: &str,
        last_collected_ut: u64,
        last_collected: Collected,
        last_calculated: f64,
        last_stored: f64,
    ) {
        self.keyword("RDSTATE", slot);
        self.quoted('\'', dimension_id);
        self.word_u64(last_collected_ut);
        match last_collected {
            Collected::Integer(value) => {
                self.text.push(' ');
                self.i64(value);
            }
            Collected::Float(value) => self.word_f64(value),
        }
        self.word_f64(last_calculated);
        self.word_f64(last_stored);
        self.text.push('\n');
    }

    pub fn chart_state(&mut self, last_collected_ut: u64, last_updated_ut: u64) {
        self.text.push_str("RSSTATE");
        self.word_u64(last_collected_ut);
        self.word_u64(last_updated_ut);
        self.text.push('\n');
    }

    pub fn end(&mut self, end: &ResponseEnd) {
        self.text.push_str("REND ");
        self.i64(end.update_every);
        self.word_u64(end.db_first_entry as u64);
        self.word_u64(end.db_last_entry as u64);
        // two spaces after "true", so that both have the same width
        self.text.push_str(if end.start_streaming {
            " true  "
        } else {
            " false "
        });
        self.u64(end.after as u64);
        self.word_u64(end.before as u64);
        self.word_u64(end.wall_clock as u64);
        self.text.push('\n');
    }

    /// The whole answer for a chart the child does not have, so that the parent does not wait for it.
    pub fn unknown_chart(&mut self, chart_id: &str, now: i64) {
        self.begin_chart(0, chart_id);
        self.end(&ResponseEnd {
            start_streaming: true,
            wall_clock: now,
            ..Default::default()
        });
    }
}

/// A line of an answer as the parent reads it (`pluginsd_replication.c`).
///
/// `slot` is the `SLOT:` word when there is one; the caller ignores values above its limit. Numbers may be in any of
/// the encodings.
#[derive(Clone, Debug, PartialEq)]
pub enum Line<'a> {
    /// `RBEGIN`. An empty or missing chart id means the chart of the last `RBEGIN` that had one.
    Begin {
        slot: Option<u64>,
        chart_id: Option<&'a str>,
        /// Start and end of the point the following [`Line::Set`] lines belong to.
        times: Option<(i64, i64)>,
        wall_clock: Option<i64>,
    },
    /// `RSET`. A value that is not a number is NaN with [`EMPTY_SLOT`]; a missing one is 0, as in C.
    Set {
        slot: Option<u64>,
        dimension_id: Option<&'a str>,
        value: f64,
        flags: SnFlags,
    },
    /// `RDSTATE`. The collected value is left as text: whether it is a float depends on the dimension.
    DimensionState {
        slot: Option<u64>,
        dimension_id: Option<&'a str>,
        last_collected_ut: u64,
        last_collected: Option<&'a str>,
        last_calculated: f64,
        last_stored: f64,
    },
    /// `RSSTATE`.
    ChartState {
        last_collected_ut: u64,
        last_updated_ut: u64,
    },
    /// `REND`. A boolean that is not `true` or `false` counts as `false`; a missing clock is `None`.
    End {
        end: ResponseEnd,
        bad_boolean: bool,
        wall_clock: Option<i64>,
    },
}

/// Reads the value of a [`Line::DimensionState`] as `float` says the sender wrote it.
pub fn parse_collected(word: &str, float: bool) -> Collected {
    if float {
        Collected::Float(str2ndd_encoded(word.as_bytes()).0)
    } else {
        Collected::Integer(str2ll_encoded(word.as_bytes()))
    }
}

/// `pluginsd_parse_storage_number_flags()`.
fn parse_flags(word: &str) -> SnFlags {
    let mut flags = SnFlags::NONE;
    for c in word.bytes() {
        match c {
            b'A' => flags = flags.with(SnFlags::NOT_ANOMALOUS),
            b'R' => flags = flags.with(SnFlags::RESET),
            b'E' => return EMPTY_SLOT,
            _ => {}
        }
    }
    flags
}

impl<'a> Line<'a> {
    /// Reads the words of a line, split by the protocol parser. `None` for another command, and for a `REND` with too
    /// few words, which ends the connection.
    pub fn parse(words: &[&'a str]) -> Option<Self> {
        let slot = words
            .get(1)
            .and_then(|w| w.strip_prefix("SLOT:"))
            .map(|w| str2ull_encoded(w.as_bytes()));
        let at = |i: usize| words.get(i + usize::from(slot.is_some())).copied();
        let encoded = |word: &str| str2ull_encoded(word.as_bytes());
        let number = |word: Option<&str>| word.map_or(0, encoded);
        let real = |word: &str| str2ndd_encoded(word.as_bytes()).0;
        let double = |word: Option<&str>| word.map_or(0.0, real);

        Some(match *words.first()? {
            "RBEGIN" => Line::Begin {
                slot,
                chart_id: at(1).filter(|id| !id.is_empty()),
                times: at(2)
                    .zip(at(3))
                    .map(|(s, e)| (encoded(s) as i64, encoded(e) as i64)),
                wall_clock: at(4).map(|w| encoded(w) as i64),
            },
            "RSET" => {
                let value = real(at(2).filter(|w| !w.is_empty()).unwrap_or("NAN"));
                let mut flags = parse_flags(at(3).unwrap_or(""));
                let value = if !value.is_finite() || flags == EMPTY_SLOT {
                    flags = EMPTY_SLOT;
                    f64::NAN
                } else {
                    value
                };
                Line::Set {
                    slot,
                    dimension_id: at(1),
                    value,
                    flags,
                }
            }
            "RDSTATE" => Line::DimensionState {
                slot,
                dimension_id: at(1),
                last_collected_ut: number(at(2)),
                last_collected: at(3),
                last_calculated: double(at(4)),
                last_stored: double(at(5)),
            },
            "RSSTATE" => Line::ChartState {
                last_collected_ut: number(words.get(1).copied()),
                last_updated_ut: number(words.get(2).copied()),
            },
            "REND" if words.len() >= 7 => {
                let time = |i: usize| number(words.get(i).copied()) as i64;
                let boolean = words.get(4).and_then(|w| parse_boolean(w));
                let wall_clock = words
                    .get(7)
                    .filter(|w| !w.is_empty())
                    .map(|w| encoded(w) as i64);
                Line::End {
                    end: ResponseEnd {
                        update_every: time(1),
                        db_first_entry: time(2),
                        db_last_entry: time(3),
                        start_streaming: boolean.unwrap_or(false),
                        after: time(5),
                        before: time(6),
                        wall_clock: wall_clock.unwrap_or(0),
                    },
                    bad_boolean: boolean.is_none(),
                    wall_clock,
                }
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests;
