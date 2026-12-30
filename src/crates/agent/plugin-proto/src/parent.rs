// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands a parent sends down to a child, as `stream_sender_execute_commands()` reads them. They differ from
//! the other direction: words are separated by white space only, the end of a payload must be a line of its own,
//! and what the child does not understand is ignored.

use nd_base::Seconds;

use crate::Words;
use crate::command::{Access, JsonKind};
use crate::number;
use crate::{DEFERRED_MAX, Error, FUNCTION_TIMEOUT_DEFAULT, LINE_MAX};

/// A function the parent asks the child to run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Call<'a> {
    pub transaction: &'a [u8],
    pub timeout_s: i32,
    /// The function and its arguments.
    pub function: &'a [u8],
    pub access: Access,
    pub source: Option<&'a [u8]>,
}

/// What a parent wants of the history of a chart. On the wire "no history" is two times of zero, which only the parser
/// here and [`write::replay_chart`](crate::write::replay_chart) know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryRequest {
    /// Live samples follow without any history.
    GoLive,
    /// The samples from `after` to `before`, neither of them zero.
    Range {
        after: Seconds,
        before: Seconds,
        /// Live samples follow the answer.
        then_live: bool,
    },
}

/// A replication request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReplayRequest<'a> {
    pub chart: &'a [u8],
    pub history: HistoryRequest,
}

/// One command of a parent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParentCommand<'a> {
    Function(Call<'a>),
    Cancel {
        transaction: &'a [u8],
    },
    Progress {
        transaction: &'a [u8],
    },
    ReplayChart(ReplayRequest<'a>),
    /// The handler validates the ids and the url.
    NodeId {
        claim_id: Option<&'a [u8]>,
        node_id: Option<&'a [u8]>,
        url: Option<&'a [u8]>,
    },
}

/// What a line amounted to.
#[derive(Debug, PartialEq)]
pub enum ParentEvent<'a> {
    Command(ParentCommand<'a>),
    /// A function call with a payload, complete.
    Payload {
        header: CallHeader,
        payload: Vec<u8>,
    },
    /// A `JSON` payload, complete. C handles only the stream path on this side.
    Json {
        kind: JsonKind,
        payload: Vec<u8>,
    },
    /// C logs the line and goes on: an unknown command or one that lacks words.
    Ignored,
}

/// The first line of `FUNCTION_PAYLOAD`, owned while the payload arrives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallHeader {
    line: Vec<u8>,
}

impl CallHeader {
    /// The call, or `None` when the line lacked words; the payload is consumed all the same.
    pub fn call(&self) -> Option<Call<'_>> {
        let mut words = Words::whitespace(&self.line);
        words.next();
        call(&mut words)
    }

    /// The content type the parent declared for the payload.
    pub fn content_type(&self) -> Option<&[u8]> {
        Words::whitespace(&self.line).nth(6)
    }
}

fn call<'a>(words: &mut Words<'a>) -> Option<Call<'a>> {
    let mut required = || words.next().filter(|w| !w.is_empty());
    let (transaction, timeout, function) = (required()?, required()?, required()?);
    let timeout_s = match number::decimal_i32(timeout) {
        n if n > 0 => n,
        _ => FUNCTION_TIMEOUT_DEFAULT,
    };
    let access = words
        .next()
        .map_or(Access::default(), Access::from_hex_or_role);
    Some(Call {
        transaction,
        timeout_s,
        function,
        access,
        source: words.next(),
    })
}

fn replay_endpoint(word: &[u8]) -> Option<i64> {
    if !word.first()?.is_ascii_digit() || !word.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(word).ok()?.parse().ok()
}

#[derive(Debug)]
enum Pending {
    Call(CallHeader),
    Json(JsonKind),
}

/// The parser of a child's connection to its parent.
#[derive(Debug, Default)]
pub struct ParentParser {
    pending: Option<Pending>,
    payload: Vec<u8>,
}

impl ParentParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// The length the next line may have, newline included; for
    /// [`LineBuffer::next_line_within`](crate::LineBuffer::next_line_within). Ask before every line.
    ///
    /// C reads commands into a fixed buffer and drops the connection when a line fills it. Payload lines are moved
    /// out of that buffer in pieces, so only the size of the whole payload bounds them.
    pub fn line_limit(&self) -> usize {
        match self.pending {
            None => LINE_MAX,
            Some(_) => DEFERRED_MAX,
        }
    }

    /// Takes the next line, with or without its newline. `Ok(None)` is a line that opens or continues a payload.
    pub fn parse<'a>(&mut self, line: &'a [u8]) -> Result<Option<ParentEvent<'a>>, Error> {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        // the newline counts against the limit
        if self.pending.is_none() && line.len() >= LINE_MAX {
            return Err(Error::LineTooLong);
        }
        let line = &line[..memchr::memchr(0, line).unwrap_or(line.len())];

        let Some(pending) = &self.pending else {
            return Ok(self.command(line));
        };
        let end_keyword: &'static str = match pending {
            Pending::Call(_) => "FUNCTION_PAYLOAD_END",
            Pending::Json(_) => "JSON_PAYLOAD_END",
        };
        if line == end_keyword.as_bytes() {
            let payload = std::mem::take(&mut self.payload);
            return Ok(self.pending.take().map(|pending| match pending {
                Pending::Call(header) => ParentEvent::Payload { header, payload },
                Pending::Json(kind) => ParentEvent::Json { kind, payload },
            }));
        }
        if self.payload.len() + line.len() + 1 > DEFERRED_MAX {
            return Err(Error::BodyTooLarge { end_keyword });
        }
        self.payload.extend_from_slice(line);
        self.payload.push(b'\n');
        Ok(None)
    }

    /// `None` when the line only opens a payload.
    fn command<'a>(&mut self, line: &'a [u8]) -> Option<ParentEvent<'a>> {
        let mut words = Words::whitespace(line);
        let command = match words.next() {
            Some(b"FUNCTION") => call(&mut words).map(ParentCommand::Function),
            Some(b"FUNCTION_PAYLOAD") => {
                self.pending = Some(Pending::Call(CallHeader {
                    line: line.to_vec(),
                }));
                return None;
            }
            Some(b"FUNCTION_CANCEL") => words
                .next()
                .filter(|w| !w.is_empty())
                .map(|transaction| ParentCommand::Cancel { transaction }),
            Some(b"FUNCTION_PROGRESS") => words
                .next()
                .filter(|w| !w.is_empty())
                .map(|transaction| ParentCommand::Progress { transaction }),
            Some(b"REPLAY_CHART") => match (words.next(), words.next(), words.next(), words.next())
            {
                (Some(chart), Some(start), Some(after), Some(before)) => {
                    let history = replay_endpoint(after)
                        .zip(replay_endpoint(before))
                        // one time that is zero or not a time: there is no range
                        .filter(|&(after, before)| after != 0 && before != 0)
                        .map_or(HistoryRequest::GoLive, |(after, before)| {
                            HistoryRequest::Range {
                                after,
                                before,
                                then_live: start == b"true",
                            }
                        });
                    Some(ParentCommand::ReplayChart(ReplayRequest { chart, history }))
                }
                _ => None,
            },
            Some(b"NODE_ID") => Some(ParentCommand::NodeId {
                claim_id: words.next(),
                node_id: words.next(),
                url: words.next(),
            }),
            Some(b"JSON") => {
                self.pending = Some(Pending::Json(JsonKind::from_name(
                    words.next().unwrap_or(b""),
                )));
                return None;
            }
            _ => None,
        };
        Some(command.map_or(ParentEvent::Ignored, ParentEvent::Command))
    }
}
