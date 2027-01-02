// SPDX-License-Identifier: GPL-3.0-or-later
//! `json_tokener_parse()` of json-c 0.18 with its default, lenient flags.
//!
//! The C parent reads models with it, so what it accepts is what a child may send: comments,
//! single quotes, trailing commas, `NaN`, `Infinity`, any bytes inside strings, and more.
//! A JSON library cannot be configured to do the same.

use std::collections::BTreeMap;

/// Containers nested deeper than this hold nothing (`JSON_TOKENER_DEFAULT_DEPTH` - 1).
const MAX_DEPTH: usize = 31;

#[derive(Debug, PartialEq)]
pub(crate) enum Value {
    Null,
    Bool(bool),
    /// json-c reads an unsigned integer beyond `i64::MAX` back as `i64::MAX`.
    Int(i64),
    Double(f64),
    /// Not necessarily UTF-8.
    String(Vec<u8>),
    Array(Vec<Value>),
    /// Of repeated keys the last one wins.
    Object(BTreeMap<Vec<u8>, Value>),
}

/// Why parsing stopped before the end of the root value.
enum Stop {
    Error,
    /// The input ends inside a comment that follows a nested value. json-c then returns that
    /// value as if it were the whole document.
    Early(Value),
}

enum Space {
    Bad,
    /// The input ends inside a comment.
    Unterminated,
}

impl From<Space> for Stop {
    fn from(_: Space) -> Self {
        Stop::Error
    }
}

/// The first value of `input`, which ends at its first NUL. What follows it is ignored,
/// except that a malformed comment right after it refuses the whole input.
///
/// `None` where json-c reports an error. A `null` document is `Some(Value::Null)`.
pub(crate) fn parse(input: &[u8]) -> Option<Value> {
    let end = input.iter().position(|&b| b == 0).unwrap_or(input.len());
    let mut parser = Parser {
        input: &input[..end],
        at: 0,
    };
    match parser.value(0) {
        Ok(value) | Err(Stop::Early(value)) => Some(value),
        Err(Stop::Error) => None,
    }
}

struct Parser<'a> {
    input: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    /// The next byte, 0 at the end.
    fn peek(&self) -> u8 {
        self.input.get(self.at).copied().unwrap_or(0)
    }

    fn next(&mut self) -> u8 {
        let byte = self.peek();
        if byte != 0 {
            self.at += 1;
        }
        byte
    }

    fn eat(&mut self, byte: u8) -> bool {
        let found = self.peek() == byte;
        if found {
            self.at += 1;
        }
        found
    }

    /// White space and comments, allowed between any two tokens.
    fn space(&mut self) -> Result<(), Space> {
        loop {
            while matches!(self.peek(), b' ' | b'\t' | b'\n' | b'\r') {
                self.at += 1;
            }
            if !self.eat(b'/') {
                return Ok(());
            }
            match self.next() {
                b'*' => loop {
                    match self.next() {
                        0 => return Err(Space::Unterminated),
                        // The byte after a star is consumed with it, so `**/` does not
                        // end a comment.
                        b'*' => match self.next() {
                            0 => return Err(Space::Unterminated),
                            b'/' => break,
                            _ => {}
                        },
                        _ => {}
                    }
                },
                b'/' => loop {
                    match self.next() {
                        0 => return Err(Space::Unterminated),
                        b'\n' => break,
                        _ => {}
                    }
                },
                _ => return Err(Space::Bad),
            }
        }
    }

    /// A value with the space around it. `depth` is the number of containers around it.
    fn value(&mut self, depth: usize) -> Result<Value, Stop> {
        self.space()?;
        let value = match self.peek() {
            b'{' => self.object(depth)?,
            b'[' => self.array(depth)?,
            quote @ (b'"' | b'\'') => {
                self.at += 1;
                Value::String(self.string(quote)?)
            }
            b'0'..=b'9' | b'-' => self.number(depth)?,
            b'i' | b'I' => self.infinity(f64::INFINITY)?,
            b'n' | b'N' if self.word(b"null") => Value::Null,
            b'n' | b'N' if self.word(b"nan") => Value::Double(f64::NAN),
            b't' | b'T' if self.word(b"true") => Value::Bool(true),
            b'f' | b'F' if self.word(b"false") => Value::Bool(false),
            _ => return Err(Stop::Error),
        };
        match self.space() {
            Ok(()) => Ok(value),
            Err(Space::Unterminated) => Err(Stop::Early(value)),
            Err(Space::Bad) => Err(Stop::Error),
        }
    }

    /// Consumes `word`, in any case, when it is next.
    fn word(&mut self, word: &[u8]) -> bool {
        let found = self.input[self.at..]
            .get(..word.len())
            .is_some_and(|next| next.eq_ignore_ascii_case(word));
        if found {
            self.at += word.len();
        }
        found
    }

    fn infinity(&mut self, value: f64) -> Result<Value, Stop> {
        if self.word(b"infinity") {
            Ok(Value::Double(value))
        } else {
            Err(Stop::Error)
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, Stop> {
        self.at += 1;
        let mut members = BTreeMap::new();
        loop {
            self.space()?;
            // Also after a comma.
            if self.eat(b'}') {
                break;
            }
            let quote = self.next();
            if !matches!(quote, b'"' | b'\'') {
                return Err(Stop::Error);
            }
            let mut key = self.string(quote)?;
            // Keys are C strings, unlike string values.
            if let Some(nul) = key.iter().position(|&b| b == 0) {
                key.truncate(nul);
            }
            self.space()?;
            if !self.eat(b':') {
                return Err(Stop::Error);
            }
            self.space()?;
            if depth >= MAX_DEPTH {
                return Err(Stop::Error);
            }
            members.insert(key, self.value(depth + 1)?);
            if self.eat(b'}') {
                break;
            }
            if !self.eat(b',') {
                return Err(Stop::Error);
            }
        }
        Ok(Value::Object(members))
    }

    fn array(&mut self, depth: usize) -> Result<Value, Stop> {
        self.at += 1;
        let mut items = Vec::new();
        loop {
            self.space()?;
            // Also after a comma.
            if self.eat(b']') {
                break;
            }
            if depth >= MAX_DEPTH {
                return Err(Stop::Error);
            }
            items.push(self.value(depth + 1)?);
            if self.eat(b']') {
                break;
            }
            if !self.eat(b',') {
                return Err(Stop::Error);
            }
        }
        Ok(Value::Array(items))
    }

    /// The rest of a string that `quote` opened. Control characters are kept.
    fn string(&mut self, quote: u8) -> Result<Vec<u8>, Stop> {
        let mut out = Vec::new();
        loop {
            match self.next() {
                0 => return Err(Stop::Error),
                byte if byte == quote => return Ok(out),
                b'\\' => match self.next() {
                    byte @ (b'"' | b'\\' | b'/') => out.push(byte),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'u' => self.unicode(&mut out)?,
                    _ => return Err(Stop::Error),
                },
                byte => out.push(byte),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, Stop> {
        let mut unit = 0;
        for _ in 0..4 {
            let digit = char::from(self.next()).to_digit(16).ok_or(Stop::Error)?;
            unit = unit << 4 | digit;
        }
        Ok(unit)
    }

    /// The rest of a `\u` escape, with the one that completes a surrogate pair. A surrogate
    /// without its other half becomes U+FFFD.
    fn unicode(&mut self, out: &mut Vec<u8>) -> Result<(), Stop> {
        let mut unit = self.hex4()?;
        while (0xd800..0xdc00).contains(&unit) && self.input[self.at..].starts_with(b"\\u") {
            self.at += 2;
            let low = self.hex4()?;
            if (0xdc00..0xe000).contains(&low) {
                unit = 0x10000 + ((unit & 0x3ff) << 10) + (low & 0x3ff);
            } else {
                push_char(out, char::REPLACEMENT_CHARACTER);
                unit = low;
            }
        }
        // `from_u32` refuses exactly the surrogates that are left.
        push_char(
            out,
            char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER),
        );
        Ok(())
    }

    /// Without fraction and exponent a number is an integer, so `-0` is a positive zero.
    fn number(&mut self, depth: usize) -> Result<Value, Stop> {
        let start = self.at;
        let (mut exponent, mut minus, mut plus, mut double) = (false, true, false, false);
        loop {
            let byte = self.peek();
            let accepted = match byte {
                b'0'..=b'9' => true,
                b'e' | b'E' => !exponent,
                b'-' => minus,
                b'+' => plus,
                b'.' => !double,
                _ => false,
            };
            if !accepted {
                break;
            }
            let signs = matches!(byte, b'.' | b'e' | b'E');
            exponent |= matches!(byte, b'e' | b'E');
            double |= signs;
            (minus, plus) = (signs, signs);
            self.at += 1;
        }

        let mut text = &self.input[start..self.at];
        let next = self.peek();
        if depth > 0 && !b",]}/Ii \t\n\r".contains(&next) {
            return Err(Stop::Error);
        }
        if text == b"-" && matches!(next, b'i' | b'I') {
            return self.infinity(f64::NEG_INFINITY);
        }
        if double {
            // An unfinished exponent is dropped: `3.5e+` is 3.5.
            while text.len() > 1 && matches!(text.last(), Some(b'e' | b'E' | b'-' | b'+')) {
                text = &text[..text.len() - 1];
            }
        }

        // The scan admits ASCII only.
        let text = std::str::from_utf8(text).map_err(|_| Stop::Error)?;
        if double {
            return text.parse().map(Value::Double).map_err(|_| Stop::Error);
        }
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.is_empty() {
            return Err(Stop::Error);
        }
        // Only digits are left, so parsing fails on overflow alone, which saturates.
        let limit = if text.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        };
        Ok(Value::Int(text.parse().unwrap_or(limit)))
    }
}

fn push_char(out: &mut Vec<u8>, c: char) {
    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

#[cfg(test)]
mod tests {
    use super::{Value, parse};
    use std::fmt::Write;

    fn hex(out: &mut String, bytes: &[u8]) {
        for b in bytes {
            let _ = write!(out, "{b:02x}");
        }
    }

    /// The form the C program printed the trees of json-c in.
    fn dump(out: &mut String, value: &Value) {
        match value {
            Value::Null => out.push('n'),
            Value::Bool(b) => out.push_str(if *b { "b1" } else { "b0" }),
            Value::Int(i) => {
                let _ = write!(out, "i{i}");
            }
            Value::Double(d) => {
                let d = if d.is_nan() { f64::NAN } else { *d };
                let _ = write!(out, "d{:016x}", d.to_bits());
            }
            Value::String(s) => {
                out.push('s');
                hex(out, s);
            }
            Value::Array(items) => {
                out.push('[');
                for item in items {
                    dump(out, item);
                    out.push(',');
                }
                out.push(']');
            }
            Value::Object(members) => {
                out.push('{');
                for (key, value) in members {
                    hex(out, key);
                    out.push(':');
                    dump(out, value);
                    out.push(',');
                }
                out.push('}');
            }
        }
    }

    /// `E` where the parser fails, and for a `null` document, which C cannot tell apart.
    fn result(input: &[u8]) -> String {
        let mut out = String::new();
        match parse(input) {
            None | Some(Value::Null) => out.push('E'),
            Some(value) => dump(&mut out, &value),
        }
        out
    }

    /// Each line is an input in hex and what `json_tokener_parse()` of json-c 0.18 made of
    /// it, printed by a C program. The inputs are a hand-written list of the lenient syntax
    /// and random mutations of it.
    #[test]
    fn parses_as_json_c() {
        let golden = include_str!("../../tests/fixtures/jsonc.txt");
        assert!(!golden.is_empty());
        for line in golden.lines() {
            let (input, expected) = line.split_once(' ').unwrap();
            let input: Vec<u8> = (0..input.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&input[i..i + 2], 16).unwrap())
                .collect();
            assert_eq!(result(&input), expected, "{}", input.escape_ascii());
        }
    }
}
