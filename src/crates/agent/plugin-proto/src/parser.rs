// SPDX-License-Identifier: GPL-3.0-or-later
//! Line framing, keyword dispatch and deferred bodies.

use crate::DEFERRED_MAX;
use crate::Words;
use crate::command::{self as cmd, Command, JsonKind};

/// Which keywords a peer may send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repertoire {
    /// An external plugin of this host.
    Plugins,
    /// A child streaming to us.
    Streaming,
}

/// Why the peer must be disconnected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a keyword, or not one this peer may send.
    UnknownKeyword,
    Malformed {
        keyword: &'static str,
        reason: &'static str,
    },
    /// A deferred body passed [`DEFERRED_MAX`] without its end keyword.
    BodyTooLarge { end_keyword: &'static str },
    /// A line passed the limit of its connection: [`DEFERRED_MAX`], or [`LINE_MAX`](crate::LINE_MAX) for a
    /// command of a parent.
    LineTooLong,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownKeyword => f.write_str("unknown keyword"),
            Self::Malformed { keyword, reason } => write!(f, "keyword {keyword}: {reason}"),
            Self::BodyTooLarge { end_keyword } => write!(
                f,
                "deferred body is too big while waiting for {end_keyword}"
            ),
            Self::LineTooLong => f.write_str("line is too long"),
        }
    }
}

impl std::error::Error for Error {}

/// What a deferred body belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BodyKind {
    FunctionResult { transaction: Option<Vec<u8>> },
    Json(JsonKind),
}

impl BodyKind {
    pub fn end_keyword(&self) -> &'static str {
        match self {
            Self::FunctionResult { .. } => "FUNCTION_RESULT_END",
            Self::Json(_) => "JSON_PAYLOAD_END",
        }
    }
}

/// A complete deferred body: every line as received, newlines included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub kind: BodyKind,
    pub data: Vec<u8>,
}

/// What a line amounted to.
#[derive(Clone, Debug, PartialEq)]
pub enum Event<'a> {
    Command(Command<'a>),
    /// The end keyword of a deferred body arrived.
    Body(Body),
}

#[derive(Debug)]
struct Deferred {
    body: Body,
    discard: bool,
}

/// The parser of one connection. Its only state is the deferred body in progress.
#[derive(Debug)]
pub struct Parser {
    repertoire: Repertoire,
    deferred: Option<Deferred>,
}

/// The first white space separated token of a line, for spotting an end keyword. Quotes mean nothing here.
fn first_token(line: &[u8]) -> &[u8] {
    let space = |c: &u8| matches!(c, b' ' | b'\t'..=b'\r' | b'=');
    let start = line.iter().position(|c| !space(c)).unwrap_or(line.len());
    let line = &line[start..];
    let end = line.iter().position(space).unwrap_or(line.len());
    &line[..end]
}

impl Parser {
    pub fn new(repertoire: Repertoire) -> Self {
        Self {
            repertoire,
            deferred: None,
        }
    }

    pub fn repertoire(&self) -> Repertoire {
        self.repertoire
    }

    /// The body being collected, if any. It is lost if the connection ends now.
    pub fn deferred(&self) -> Option<&BodyKind> {
        self.deferred.as_ref().map(|d| &d.body.kind)
    }

    /// Stops keeping the lines of the body in progress, for a result nobody waits for. The end keyword is still
    /// reported, with no data, and the size limit no longer applies.
    pub fn discard_body(&mut self) {
        if let Some(deferred) = &mut self.deferred {
            deferred.discard = true;
            deferred.body.data = Vec::new();
        }
    }

    /// What came of the body in progress, for a connection that ends inside it.
    pub fn take_body(&mut self) -> Option<Vec<u8>> {
        self.deferred.take().map(|d| d.body.data)
    }

    /// Takes the next line, with its newline. `Ok(None)` is a blank line or a line of a deferred body.
    #[inline]
    pub fn parse<'a>(&mut self, line: &'a [u8]) -> Result<Option<Event<'a>>, Error> {
        if self.deferred.is_some() {
            return self.body_line(line);
        }
        let mut words = Words::pluginsd(line);
        let Some(keyword) = words.next() else {
            return Ok(None);
        };
        let command = self.command(keyword, words)?;
        match &command {
            Command::ResultBegin(result) => self.defer(BodyKind::FunctionResult {
                transaction: result.transaction.map(<[u8]>::to_vec),
            }),
            Command::Json(kind) => self.defer(BodyKind::Json(*kind)),
            _ => {}
        }
        Ok(Some(Event::Command(command)))
    }

    fn defer(&mut self, kind: BodyKind) {
        self.deferred = Some(Deferred {
            body: Body {
                kind,
                data: Vec::new(),
            },
            discard: false,
        });
    }

    fn body_line<'a>(&mut self, line: &'a [u8]) -> Result<Option<Event<'a>>, Error> {
        // C handles lines as strings, so a NUL ends one
        let line = &line[..memchr::memchr(0, line).unwrap_or(line.len())];
        let Some(deferred) = &mut self.deferred else {
            return Ok(None);
        };
        let end_keyword = deferred.body.kind.end_keyword();
        if first_token(line) == end_keyword.as_bytes() {
            return Ok(self.deferred.take().map(|d| Event::Body(d.body)));
        }
        if !deferred.discard {
            if deferred.body.data.len() + line.len() > DEFERRED_MAX {
                return Err(Error::BodyTooLarge { end_keyword });
            }
            deferred.body.data.extend_from_slice(line);
        }
        Ok(None)
    }

    #[inline]
    fn command<'a>(&self, keyword: &[u8], words: Words<'a>) -> Result<Command<'a>, Error> {
        use Repertoire::{Plugins, Streaming};

        macro_rules! parse {
            ($name:literal, $result:expr) => {
                $result.map_err(|reason| Error::Malformed {
                    keyword: $name,
                    reason,
                })
            };
        }
        let plugins = self.repertoire == Plugins;
        let streaming = self.repertoire == Streaming;

        match keyword {
            b"SET2" if streaming => parse!("SET2", cmd::set2(words)),
            b"BEGIN2" if streaming => parse!("BEGIN2", cmd::begin2(words)),
            b"END2" if streaming => Ok(Command::End2),
            b"SET" => parse!("SET", cmd::set(words)),
            b"BEGIN" => parse!("BEGIN", cmd::begin(words)),
            b"END" => parse!("END", cmd::end(words)),
            b"RSET" if streaming => parse!("RSET", cmd::replay_set(words)),
            b"RBEGIN" if streaming => parse!("RBEGIN", cmd::replay_begin(words)),
            b"RDSTATE" if streaming => parse!("RDSTATE", cmd::replay_dimension_state(words)),
            b"RSSTATE" if streaming => parse!("RSSTATE", cmd::replay_chart_state(words)),
            b"REND" if streaming => parse!("REND", cmd::replay_end(words)),
            b"DIMENSION" => parse!("DIMENSION", cmd::dimension(words)),
            b"CHART" => parse!("CHART", cmd::chart(words)),
            b"CHART_DEFINITION_END" if streaming => {
                parse!("CHART_DEFINITION_END", cmd::definition_end(words))
            }
            b"CLABEL" => parse!("CLABEL", cmd::chart_label(words)),
            b"CLABEL_COMMIT" => Ok(Command::ChartLabelCommit),
            b"FUNCTION" => parse!("FUNCTION", cmd::function(words)),
            b"FUNCTION_DEL" => parse!("FUNCTION_DEL", cmd::function_del(words)),
            b"FUNCTION_RESULT_BEGIN" => parse!("FUNCTION_RESULT_BEGIN", cmd::result_begin(words)),
            b"FUNCTION_PROGRESS" => parse!("FUNCTION_PROGRESS", cmd::progress(words)),
            b"JSON" if streaming => parse!("JSON", cmd::json(words)),
            b"LABEL" => parse!("LABEL", cmd::host_label(words)),
            b"OVERWRITE" => Ok(Command::Overwrite),
            b"VARIABLE" => parse!("VARIABLE", cmd::variable(words)),
            b"CLAIMED_ID" if streaming => parse!("CLAIMED_ID", cmd::claimed_id(words)),
            b"HOST" if plugins => parse!("HOST", cmd::host(words)),
            b"HOST_DEFINE" if plugins => parse!("HOST_DEFINE", cmd::host_define(words)),
            b"HOST_DEFINE_END" if plugins => Ok(Command::HostDefineEnd),
            b"HOST_LABEL" if plugins => parse!("HOST_LABEL", cmd::define_label(words)),
            b"FLUSH" if plugins => Ok(Command::Flush),
            b"DISABLE" if plugins => Ok(Command::Disable),
            b"EXIT" if plugins => Ok(Command::Exit),
            b"CONFIG" if plugins => parse!("CONFIG", cmd::config(words)),
            b"TRUST_DURATIONS" if plugins => parse!("TRUST_DURATIONS", cmd::trust_durations(words)),
            b"PLUGIN_KEEPALIVE" if plugins => Ok(Command::Keepalive),
            b"DYNCFG_ENABLE"
            | b"DYNCFG_REGISTER_MODULE"
            | b"DYNCFG_REGISTER_JOB"
            | b"DYNCFG_RESET"
            | b"REPORT_JOB_STATUS"
            | b"DELETE_JOB" => Ok(Command::Obsolete),
            _ => Err(Error::UnknownKeyword),
        }
    }
}

/// The most memory that a [`LineBuffer`] keeps for the next line.
const KEPT: usize = 64 * 1024;

/// Cuts a byte stream into lines. A line that arrives whole is borrowed from the input; only one split across reads
/// is copied.
#[derive(Debug, Default)]
pub struct LineBuffer {
    partial: Vec<u8>,
    complete: bool,
}

impl LineBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// The next line of `input`, newline included, advancing `input` past it. `Ok(None)` when `input` is used up;
    /// an unfinished line is kept for the next call. A line may be up to [`DEFERRED_MAX`] bytes long.
    #[inline]
    pub fn next_line<'a, 'i: 'a>(
        &'a mut self,
        input: &mut &'i [u8],
    ) -> Result<Option<&'a [u8]>, Error> {
        self.next_line_within(input, DEFERRED_MAX)
    }

    /// Like [`Self::next_line`] for a line of at most `limit` bytes, newline included. A longer one fails as soon as
    /// it is seen to be longer, so no more than `limit` bytes are kept.
    #[inline]
    pub fn next_line_within<'a, 'i: 'a>(
        &'a mut self,
        input: &mut &'i [u8],
        limit: usize,
    ) -> Result<Option<&'a [u8]>, Error> {
        if self.complete {
            if self.partial.capacity() > KEPT {
                // one long line does not hold its memory until the connection ends
                self.partial = Vec::new();
            } else {
                self.partial.clear();
            }
            self.complete = false;
        }
        let data: &'i [u8] = input;
        let newline = memchr::memchr(b'\n', data);
        let taken = newline.map_or(data.len(), |at| at + 1);
        let (head, tail) = data.split_at(taken);
        if self.partial.len() + head.len() > limit {
            return Err(Error::LineTooLong);
        }
        *input = tail;
        if newline.is_none() {
            self.partial.extend_from_slice(head);
            return Ok(None);
        }
        if self.partial.is_empty() {
            return Ok(Some(head));
        }
        self.partial.extend_from_slice(head);
        self.complete = true;
        Ok(Some(&self.partial))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_long_line_gives_its_memory_back() {
        let mut lines = LineBuffer::new();
        let long = vec![b'x'; 4 * KEPT];
        assert_eq!(lines.next_line(&mut long.as_slice()).unwrap(), None);
        let line = lines.next_line(&mut b"\n".as_slice()).unwrap().unwrap();
        assert_eq!(line.len(), long.len() + 1);
        assert_eq!(lines.next_line(&mut b"BEG".as_slice()).unwrap(), None);
        assert!(lines.partial.capacity() <= KEPT);
        let line = lines.next_line(&mut b"IN\n".as_slice()).unwrap();
        assert_eq!(line, Some(b"BEGIN\n".as_slice()));
    }
}
