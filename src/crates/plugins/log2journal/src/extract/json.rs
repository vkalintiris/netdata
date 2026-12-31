// SPDX-License-Identifier: GPL-3.0-or-later
//! `json`: one object a line. A field is named by the path to its value, the keys and the indices of lists joined
//! with `_`. It is a lenient reader: raw control characters in strings and numbers such as `007` or `1.` pass.

use super::{KeyPart, MAX_KEY, MAX_VALUE, append, journal_byte};
use crate::fields::Fields;

/// Levels of keys, so that nesting cannot exhaust the stack.
const DEEPEST: usize = 99;
const LONGEST_NUMBER: usize = 8191;

pub struct Json {
    /// The path of the value that is being read, after the prefix.
    key: Vec<u8>,
    prefix: usize,
    value: Vec<u8>,
}

struct Text<'a> {
    line: &'a [u8],
    at: usize,
}

impl<'a> Text<'a> {
    /// The next byte, or 0 at the end: a line has no NUL.
    fn peek(&self) -> u8 {
        self.peek_at(0)
    }

    fn peek_at(&self, ahead: usize) -> u8 {
        self.line.get(self.at + ahead).copied().unwrap_or(0)
    }

    fn rest(&self) -> &'a [u8] {
        self.line.get(self.at..).unwrap_or_default()
    }

    fn take(&mut self) -> u8 {
        let c = self.peek();
        self.at += 1;
        c
    }

    fn skip_spaces(&mut self) {
        while self.peek().is_ascii_whitespace() || self.peek() == 0x0b {
            self.at += 1;
        }
    }

    /// Skips spaces and looks at the next byte, which has to be one of `wanted`.
    fn expect(&mut self, wanted: &str) -> Result<u8, String> {
        self.skip_spaces();
        let c = self.peek();
        if wanted.as_bytes().contains(&c) {
            return Ok(c);
        }
        let found = if c == 0 { '?' } else { char::from(c) };
        Err(format!(
            "JSON PARSER: character '{found}' is not one of the expected characters ({wanted}), at pos {}",
            self.at
        ))
    }

    fn fail<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("JSON PARSER: {what}, at position {}", self.at))
    }

    /// The four hex digits of a `\uXXXX` that starts `ahead` bytes from here.
    fn hex4(&self, ahead: usize) -> Option<u32> {
        if self.peek_at(ahead) != b'\\' || self.peek_at(ahead + 1) != b'u' {
            return None;
        }
        let from = self.at + ahead + 2;
        let digits = self.line.get(from..from + 4)?;
        digits
            .iter()
            .try_fold(0, |n, &d| Some(n * 16 + char::from(d).to_digit(16)?))
    }

    /// The character of the `\u` escape here, and how long the escape is. None when it names no character.
    fn unicode_escape(&self) -> Option<(char, usize)> {
        let first = self.hex4(0)?;
        if (0xd800..=0xdbff).contains(&first)
            && let Some(second) = self.hex4(6)
        {
            let second = second.checked_sub(0xdc00).filter(|&low| low < 0x400)?;
            let code = 0x10000 + ((first - 0xd800) << 10) + second;
            return char::from_u32(code).map(|c| (c, 12));
        }
        char::from_u32(first).map(|c| (c, 6))
    }
}

impl Json {
    pub fn new(prefix: &[u8]) -> Self {
        Self {
            key: prefix.to_vec(),
            prefix: prefix.len(),
            value: Vec::new(),
        }
    }

    pub fn extract(&mut self, line: &[u8], fields: &mut Fields) -> Result<(), String> {
        self.key.truncate(self.prefix);
        let mut text = Text { line, at: 0 };
        self.object(&mut text, 0, fields)?;
        text.skip_spaces();
        if text.at < line.len() {
            return text.fail("excess characters found after document is finished");
        }
        Ok(())
    }

    fn object(&mut self, text: &mut Text, depth: usize, fields: &mut Fields) -> Result<(), String> {
        text.expect("{")?;
        text.at += 1;
        text.skip_spaces();
        if text.peek() == b'}' {
            text.at += 1;
            return Ok(());
        }
        loop {
            let outer = self.key.len();
            self.member_key(text, depth)?;
            text.expect(":")?;
            text.at += 1;
            self.value(text, depth + 1, fields)?;
            self.key.truncate(outer);

            text.expect(",}")?;
            if text.take() == b'}' {
                return Ok(());
            }
        }
    }

    fn array(&mut self, text: &mut Text, depth: usize, fields: &mut Fields) -> Result<(), String> {
        text.at += 1;
        text.skip_spaces();
        if text.peek() == b']' {
            text.at += 1;
            return Ok(());
        }
        let mut index = 0usize;
        loop {
            let outer = self.key.len();
            self.index_key(text, depth, index)?;
            self.value(text, depth + 1, fields)?;
            self.key.truncate(outer);

            text.expect(",]")?;
            if text.take() == b']' {
                return Ok(());
            }
            index += 1;
        }
    }

    /// Starts one more level of the key.
    fn level(&mut self, text: &Text, depth: usize) -> Result<(), String> {
        if depth >= DEEPEST {
            return text.fail("object too deep");
        }
        if depth > 0 {
            if self.key.len() >= MAX_KEY {
                return text.fail("key buffer full - keys are too long");
            }
            self.key.push(b'_');
        }
        Ok(())
    }

    fn index_key(&mut self, text: &Text, depth: usize, index: usize) -> Result<(), String> {
        self.level(text, depth)?;
        let digits = index.to_string();
        if self.key.len() + digits.len() > MAX_KEY {
            return text.fail("key buffer full - keys are too long");
        }
        self.key.extend_from_slice(digits.as_bytes());
        Ok(())
    }

    fn member_key(&mut self, text: &mut Text, depth: usize) -> Result<(), String> {
        text.expect("\"")?;
        text.at += 1;
        self.level(text, depth)?;

        let mut key = KeyPart::new(&mut self.key);
        while !matches!(text.peek(), 0 | b'"') {
            let c = match text.take() {
                b'\\' => match text.take() {
                    b'u' => {
                        for _ in 0..4 {
                            if text.peek() != 0 {
                                text.at += 1;
                            }
                        }
                        b'_'
                    }
                    // control characters
                    b'n' | b't' | b'r' | b'f' | b'b' => b'_',
                    0 => {
                        text.at -= 1;
                        b'_'
                    }
                    c => journal_byte(c),
                },
                c => journal_byte(c),
            };
            if key.push(c).is_err() {
                return text.fail("key buffer full - keys are too long");
            }
        }

        text.expect("\"")?;
        text.at += 1;
        Ok(())
    }

    fn value(&mut self, text: &mut Text, depth: usize, fields: &mut Fields) -> Result<(), String> {
        match text.expect("-.0123456789tfn\"{[")? {
            b'{' => self.object(text, depth, fields),
            b'[' => self.array(text, depth, fields),
            b'"' => self.string(text, fields),
            b't' => self.word(text, "true", fields),
            b'f' => self.word(text, "false", fields),
            b'n' => self.word(text, "null", fields),
            b'.' => text.fail("unexpected character"),
            _ => self.number(text, fields),
        }
    }

    fn word(&mut self, text: &mut Text, word: &str, fields: &mut Fields) -> Result<(), String> {
        if !text.rest().starts_with(word.as_bytes()) {
            return text.fail(&format!("expected '{word}'"));
        }
        text.at += word.len();
        fields.extracted(&self.key, word.as_bytes());
        Ok(())
    }

    /// The number as it is written, not as a float would print it.
    fn number(&mut self, text: &mut Text, fields: &mut Fields) -> Result<(), String> {
        let start = text.at;
        let digits = |text: &mut Text| {
            while text.peek().is_ascii_digit() {
                text.at += 1;
            }
        };
        if text.peek() == b'-' {
            text.at += 1;
        }
        digits(text);
        if text.peek() == b'.' {
            text.at += 1;
            digits(text);
        }
        if matches!(text.peek(), b'e' | b'E') {
            text.at += 1;
            if matches!(text.peek(), b'+' | b'-') {
                text.at += 1;
            }
            digits(text);
        }

        let number = text.line.get(start..text.at).unwrap_or_default();
        if number.len() > LONGEST_NUMBER {
            return text.fail("truncated number value");
        }
        fields.extracted(&self.key, number);
        Ok(())
    }

    /// Newlines and tabs stay two characters, `\n` and `\t`. An empty string is no field.
    fn string(&mut self, text: &mut Text, fields: &mut Fields) -> Result<(), String> {
        text.at += 1;
        self.value.clear();

        loop {
            // what needs no decoding goes over in one piece
            let rest = text.rest();
            let plain = memchr::memchr2(b'"', b'\\', rest).unwrap_or(rest.len());
            let (run, _) = rest.split_at_checked(plain).unwrap_or((rest, &[]));
            let mut full = append(&mut self.value, run);
            text.at += plain;

            if full.is_ok() && text.peek() == b'\\' {
                let escaped = text.peek_at(1);
                let (bytes, length): (&[u8], usize) = match escaped {
                    b'n' => (b"\\n", 2),
                    b't' => (b"\\t", 2),
                    b'r' | b'f' | b'b' => (b" ", 2),
                    // a backslash at the very end is kept
                    0 => (b"\\", 1),
                    b'u' => match text.unicode_escape() {
                        Some((c, length)) => {
                            let mut utf8 = [0; 4];
                            full = append(
                                &mut self.value,
                                match c {
                                    '\n' => b"\\n",
                                    '\t' => b"\\t",
                                    // a value ends at a NUL for whoever reads it
                                    '\0' => b" ",
                                    c => c.encode_utf8(&mut utf8).as_bytes(),
                                },
                            );
                            (b"", length)
                        }
                        None => (b"\\u", 2),
                    },
                    _ => (
                        text.line.get(text.at + 1..text.at + 2).unwrap_or_default(),
                        2,
                    ),
                };
                full = full.and_then(|()| append(&mut self.value, bytes));
                text.at += length;
                if full.is_ok() {
                    continue;
                }
            }

            if full.is_err() {
                return text.fail(&format!(
                    "truncated string value (the most is {MAX_VALUE} bytes)"
                ));
            }
            break;
        }

        text.expect("\"")?;
        text.at += 1;
        if !self.value.is_empty() {
            fields.extracted(&self.key, &self.value);
        }
        Ok(())
    }
}
