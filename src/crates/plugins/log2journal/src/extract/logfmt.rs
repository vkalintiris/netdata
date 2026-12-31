// SPDX-License-Identifier: GPL-3.0-or-later
//! `logfmt`: `key=value` pairs, the value bare up to a space, or in `"` or `'`.

use super::{KeyPart, MAX_VALUE, append, journal_byte};
use crate::fields::Fields;

pub struct Logfmt {
    /// The prefix, and after it the key that is being read.
    key: Vec<u8>,
    prefix: usize,
    value: Vec<u8>,
}

fn is_space(c: &u8) -> bool {
    c.is_ascii_whitespace() || *c == 0x0b
}

fn skip_spaces(mut s: &[u8]) -> &[u8] {
    while let Some((c, rest)) = s.split_first()
        && is_space(c)
    {
        s = rest;
    }
    s
}

impl Logfmt {
    pub fn new(prefix: &[u8]) -> Self {
        Self {
            key: prefix.to_vec(),
            prefix: prefix.len(),
            value: Vec::new(),
        }
    }

    pub fn extract(&mut self, line: &[u8], fields: &mut Fields) -> Result<(), String> {
        let at = |rest: &[u8]| line.len() - rest.len();
        let mut rest = line;
        loop {
            rest = self.pair(skip_spaces(rest), at, fields)?;
            rest = skip_spaces(rest);
            if rest.is_empty() {
                return Ok(());
            }
        }
    }

    /// Reads one `key=value` and returns what follows it.
    fn pair<'l>(
        &mut self,
        mut rest: &'l [u8],
        at: impl Fn(&[u8]) -> usize,
        fields: &mut Fields,
    ) -> Result<&'l [u8], String> {
        self.key.truncate(self.prefix);
        let mut key = KeyPart::new(&mut self.key);
        loop {
            let (c, after) = match rest {
                [] => {
                    return Err(format!(
                        "LOGFMT PARSER: key is missing the equal sign, at position {}",
                        at(rest)
                    ));
                }
                [b'=', after @ ..] => {
                    rest = after;
                    break;
                }
                [b'\\', c, after @ ..] => (journal_byte(*c), after),
                [c, after @ ..] => (journal_byte(*c), after),
            };
            key.push(c).map_err(|()| {
                format!(
                    "LOGFMT PARSER: key buffer full - keys are too long, at position {}",
                    at(rest)
                )
            })?;
            rest = after;
        }

        let quote = match rest {
            [q @ (b'"' | b'\''), after @ ..] => {
                rest = after;
                Some(*q)
            }
            _ => None,
        };
        let end = quote.unwrap_or(b' ');

        self.value.clear();
        loop {
            // what needs no decoding goes over in one piece
            let plain = memchr::memchr2(end, b'\\', rest).unwrap_or(rest.len());
            let (bytes, after): (&[u8], &[u8]) = match rest.split_at_checked(plain) {
                Some((run, after)) if !run.is_empty() => (run, after),
                _ => match rest {
                    [b'\\', b'n', after @ ..] => (b"\\n", after),
                    [b'\\', b't', after @ ..] => (b"\\t", after),
                    [b'\\', b'r' | b'f' | b'b', after @ ..] => (b" ", after),
                    // any other escaped byte is itself; a backslash at the very end is kept
                    [b'\\', after @ ..] => after.split_at_checked(1).unwrap_or((b"\\", after)),
                    // the end of the value
                    _ => break,
                },
            };
            append(&mut self.value, bytes).map_err(|()| {
                format!(
                    "LOGFMT PARSER: truncated string value at position {} (the most is {MAX_VALUE} bytes)",
                    at(rest)
                )
            })?;
            rest = after;
        }

        if let Some(quote) = quote {
            let Some((_, after)) = rest.split_first().filter(|(c, _)| **c == quote) else {
                return Err(format!(
                    "LOGFMT PARSER: missing quote at position {}",
                    at(rest)
                ));
            };
            rest = after;
        }

        // an empty value is no field
        if !self.value.is_empty() {
            fields.extracted(&self.key, &self.value);
        }
        Ok(rest)
    }
}
