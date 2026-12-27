// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON as the C library json-c reads it, which the Agent used for the configuration of alerts. It takes more than the
//! standard: comments, `'` around texts, a comma at the end of a list, line ends in a text, `NaN`, letters in any case, and
//! bytes that are no UTF-8. Users have scripts and saved alerts that were accepted.

use crate::number;

/// Deeper lists and objects are refused, as in json-c.
const DEPTH: usize = 31;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Null,
    Boolean(bool),
    Integer(i64),
    /// Above the largest `i64`.
    Large(u64),
    Double(f64),
    Text(Vec<u8>),
    List(Vec<Value>),
    Object(Vec<(Vec<u8>, Value)>),
}

impl Value {
    /// Reads the first value of the text, and ignores what follows it, but for a comment that is wrong or does not end. An error
    /// is said in the words of json-c.
    pub(crate) fn parse(text: &[u8]) -> Result<Self, &'static str> {
        let mut reader = Reader { text, at: 0 };
        let value = reader.value(0)?;
        match reader.skip_all(COMMENT) {
            Ok(()) | Err(END_OF_DATA) => Ok(value),
            Err(error) => Err(error),
        }
    }

    /// Of a member that is there twice, the last one. `None` also if this is no object.
    pub(crate) fn get(&self, name: &str) -> Option<&Value> {
        let Self::Object(members) = self else {
            return None;
        };
        let member = members.iter().rfind(|(key, _)| key == name.as_bytes());
        member.map(|(_, value)| value)
    }

    /// What is in an object. Of a member that is there twice, the last one.
    pub(crate) fn members(&self) -> impl Iterator<Item = (&[u8], &Value)> {
        let members = match self {
            Self::Object(members) => &members[..],
            _ => &[],
        };
        members.iter().enumerate().filter_map(|(at, (key, value))| {
            let is_last = !members[at + 1..].iter().any(|(later, _)| later == key);
            is_last.then_some((&key[..], value))
        })
    }

    /// The text of a text, number or boolean, up to a NUL. Empty for null, `None` for a list or an object.
    pub(crate) fn scalar_text(&self) -> Option<Vec<u8>> {
        Some(match self {
            Self::Null => Vec::new(),
            Self::Boolean(value) => value.to_string().into(),
            Self::Integer(number) => number.to_string().into(),
            Self::Large(_) => i64::MAX.to_string().into(),
            Self::Double(number) if number.is_finite() => {
                let mut text = Vec::new();
                number::print(&mut text, *number);
                text
            }
            Self::Double(number) if number.is_nan() => b"nan".into(),
            Self::Double(infinite) => infinite.to_string().into(),
            Self::Text(text) => c_text(text).into(),
            Self::List(_) | Self::Object(_) => return None,
        })
    }
}

/// What C sees of a text.
pub(crate) fn c_text(text: &[u8]) -> &[u8] {
    let end = text.iter().position(|c| *c == 0);
    &text[..end.unwrap_or(text.len())]
}

const ENDS: &str = "continue";
/// At a zero byte.
const END_OF_DATA: &str = "unexpected end of data";
const UNEXPECTED: &str = "unexpected character";
const NUMBER: &str = "number expected";
const STRING: &str = "invalid string sequence";
const COMMENT: &str = "expected comment";

struct Reader<'a> {
    text: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Result<u8, &'static str> {
        match self.text.get(self.at) {
            Some(0) => Err(END_OF_DATA),
            Some(c) => Ok(*c),
            None => Err(ENDS),
        }
    }

    /// What follows a number or a word: also a zero byte ends it.
    fn ends_at(&self) -> Result<u8, &'static str> {
        self.text.get(self.at).copied().ok_or(ENDS)
    }

    fn next(&mut self) -> Result<u8, &'static str> {
        let c = self.peek()?;
        self.at += 1;
        Ok(c)
    }

    /// The next character that is no space and in no comment.
    fn skip(&mut self) -> Result<u8, &'static str> {
        self.skip_all(END_OF_DATA)?;
        self.peek()
    }

    /// `lone` is the error for a `/` with a zero byte behind it.
    fn skip_all(&mut self, lone: &'static str) -> Result<(), &'static str> {
        loop {
            match self.text.get(self.at) {
                Some(b' ' | b'\t' | b'\n' | b'\r') => self.at += 1,
                Some(b'/') => self.comment(lone)?,
                _ => return Ok(()),
            }
        }
    }

    fn comment(&mut self, lone: &'static str) -> Result<(), &'static str> {
        self.at += 1;
        if self.text.get(self.at) == Some(&0) {
            return Err(lone);
        }
        match self.next()? {
            // The `*` of `**/` that comes second is not seen as the start of the end.
            b'*' => while self.next()? != b'*' || self.next()? != b'/' {},
            b'/' => while self.next()? != b'\n' {},
            _ => return Err(COMMENT),
        }
        Ok(())
    }

    fn value(&mut self, depth: usize) -> Result<Value, &'static str> {
        let c = self.skip()?;
        if depth > DEPTH {
            return Err("nesting too deep");
        }
        match c {
            b'{' => self.object(depth),
            b'[' => self.list(depth),
            b'"' | b'\'' => self.string().map(Value::Text),
            b'0'..=b'9' | b'-' => self.number(depth),
            b'i' | b'I' => self.word("infinity", UNEXPECTED, Value::Double(f64::INFINITY)),
            b'n' | b'N' if matches!(self.text.get(self.at + 1), Some(b'a' | b'A')) => {
                self.word("nan", "null expected", Value::Double(f64::NAN))
            }
            b'n' | b'N' => self.word("null", "null expected", Value::Null),
            b't' | b'T' => self.word("true", "boolean expected", Value::Boolean(true)),
            b'f' | b'F' => self.word("false", "boolean expected", Value::Boolean(false)),
            _ => Err(UNEXPECTED),
        }
    }

    fn word(
        &mut self,
        word: &str,
        error: &'static str,
        value: Value,
    ) -> Result<Value, &'static str> {
        for expected in word.bytes() {
            if !self.next()?.eq_ignore_ascii_case(&expected) {
                return Err(error);
            }
        }
        // The end of a word, too, is only seen at what follows it.
        self.ends_at()?;
        Ok(value)
    }

    fn object(&mut self, depth: usize) -> Result<Value, &'static str> {
        self.at += 1;
        let mut members = Vec::new();
        loop {
            match self.skip()? {
                b'}' => break,
                b'"' | b'\'' => {}
                _ => return Err("quoted object property name expected"),
            }
            let name = c_text(&self.string()?).to_vec();
            if self.skip()? != b':' {
                return Err("object property name separator ':' expected");
            }
            self.at += 1;
            members.push((name, self.value(depth + 1)?));
            match self.skip()? {
                b'}' => break,
                b',' => self.at += 1,
                _ => return Err("object value separator ',' expected"),
            }
        }
        self.at += 1;
        Ok(Value::Object(members))
    }

    fn list(&mut self, depth: usize) -> Result<Value, &'static str> {
        self.at += 1;
        let mut values = Vec::new();
        while self.skip()? != b']' {
            values.push(self.value(depth + 1)?);
            match self.skip()? {
                b']' => break,
                b',' => self.at += 1,
                _ => return Err("array value separator ',' expected"),
            }
        }
        self.at += 1;
        Ok(Value::List(values))
    }

    fn string(&mut self) -> Result<Vec<u8>, &'static str> {
        let quote = self.next()?;
        let mut text = Vec::new();
        loop {
            match self.next()? {
                c if c == quote => return Ok(text),
                b'\\' => self.escape(&mut text)?,
                c => text.push(c),
            }
        }
    }

    fn escape(&mut self, text: &mut Vec<u8>) -> Result<(), &'static str> {
        text.push(match self.next()? {
            c @ (b'"' | b'\\' | b'/') => c,
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'u' => {
                let mut unit = self.unit()?;
                // Half a character that the other half does not follow is replaced.
                while (0xd800..0xdc00).contains(&unit) && self.text[self.at..].starts_with(b"\\u") {
                    self.at += 2;
                    let low = self.unit()?;
                    if (0xdc00..0xe000).contains(&low) {
                        unit = 0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                    } else {
                        push_character(text, unit);
                        unit = low;
                    }
                }
                push_character(text, unit);
                return Ok(());
            }
            _ => return Err(STRING),
        });
        Ok(())
    }

    fn unit(&mut self) -> Result<u32, &'static str> {
        let mut unit = 0;
        for _ in 0..4 {
            let digit = char::from(self.next()?).to_digit(16).ok_or(STRING)?;
            unit = unit << 4 | digit;
        }
        Ok(unit)
    }

    fn number(&mut self, depth: usize) -> Result<Value, &'static str> {
        let start = self.at;
        let (mut is_double, mut in_exponent) = (false, false);
        let mut may_have_sign = true;
        while let Some(&c) = self.text.get(self.at) {
            match c {
                b'0'..=b'9' => may_have_sign = false,
                b'-' if may_have_sign => may_have_sign = false,
                b'+' if may_have_sign && in_exponent => may_have_sign = false,
                b'.' if !is_double => {
                    is_double = true;
                    may_have_sign = false;
                }
                b'e' | b'E' if !in_exponent => {
                    (is_double, in_exponent, may_have_sign) = (true, true, true)
                }
                _ => break,
            }
            self.at += 1;
        }
        let mut text = &self.text[start..self.at];
        // A number may go on at the end of the text.
        let after = self.ends_at()?;
        if depth > 0 && after == 0 {
            return Err(END_OF_DATA);
        }
        if text == b"-" && matches!(after, b'i' | b'I') {
            return self.word("infinity", UNEXPECTED, Value::Double(f64::NEG_INFINITY));
        }
        let ends = matches!(
            after,
            b',' | b']' | b'}' | b'/' | b' ' | b'\t' | b'\n' | b'\r'
        );
        if depth > 0 && !ends {
            return Err(NUMBER);
        }
        while is_double && let [rest @ .., b'e' | b'E' | b'-' | b'+'] = text {
            text = rest;
        }
        let text = std::str::from_utf8(text).map_err(|_| NUMBER)?;
        if is_double {
            return text.parse().map(Value::Double).map_err(|_| NUMBER);
        }
        // A number that is too large is the largest one.
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.is_empty() {
            return Err(NUMBER);
        }
        Ok(match (text.parse(), text.starts_with('-')) {
            (Ok(number), _) => Value::Integer(number),
            (Err(_), true) => Value::Integer(i64::MIN),
            (Err(_), false) => Value::Large(text.parse().unwrap_or(u64::MAX)),
        })
    }
}

fn push_character(text: &mut Vec<u8>, unit: u32) {
    let c = char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER);
    text.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}
