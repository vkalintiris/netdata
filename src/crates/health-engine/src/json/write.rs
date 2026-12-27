// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON as the buffers of C write it.

use crate::number;

#[derive(Default)]
pub(crate) struct Json {
    text: Vec<u8>,
    /// Each member of an object in a line of its own.
    has_lines: bool,
    /// How many objects and lists are open.
    depth: usize,
}

impl Json {
    pub(crate) fn with_lines() -> Self {
        Self {
            has_lines: true,
            ..Self::default()
        }
    }

    pub(crate) fn into_text(self) -> Vec<u8> {
        self.text
    }

    /// Begins the text.
    pub(crate) fn begin(&mut self, bracket: u8) {
        self.text.push(bracket);
        self.depth += 1;
    }

    /// Begins an object or a list in a list.
    pub(crate) fn item(&mut self, bracket: u8) {
        self.comma();
        self.begin(bracket);
    }

    /// Begins an object or a list that is a member of an object.
    pub(crate) fn open(&mut self, key: &str, bracket: u8) {
        self.key(key);
        self.begin(bracket);
    }

    pub(crate) fn close(&mut self, bracket: u8) {
        self.depth -= 1;
        if bracket == b'}' {
            self.line();
        }
        self.text.push(bracket);
        if self.depth == 0 && self.has_lines {
            self.text.push(b'\n');
        }
    }

    fn line(&mut self) {
        if self.has_lines {
            self.text.push(b'\n');
            self.text.resize(self.text.len() + self.depth * 4, b' ');
        }
    }

    fn comma(&mut self) {
        if !matches!(self.text.last(), Some(b'{' | b'[')) {
            self.text.push(b',');
        }
    }

    fn key(&mut self, key: &str) {
        self.comma();
        self.line();
        self.string(key.as_bytes());
        self.text.push(b':');
    }

    fn string(&mut self, text: &[u8]) {
        self.text.push(b'"');
        for &c in text {
            match c {
                b'\n' => self.text.extend_from_slice(b"\\n"),
                b'\r' => self.text.extend_from_slice(b"\\r"),
                b'\t' => self.text.extend_from_slice(b"\\t"),
                0x08 => self.text.extend_from_slice(b"\\b"),
                0x0c => self.text.extend_from_slice(b"\\f"),
                0..b' ' => self
                    .text
                    .extend_from_slice(format!("\\u{c:04X}").as_bytes()),
                b'\\' | b'"' => self.text.extend_from_slice(&[b'\\', c]),
                _ => self.text.push(c),
            }
        }
        self.text.push(b'"');
    }

    pub(crate) fn text(&mut self, key: &str, text: impl AsRef<[u8]>) {
        self.key(key);
        self.string(text.as_ref());
    }

    pub(crate) fn texts(&mut self, key: &str, texts: impl Iterator<Item = &'static str>) {
        self.open(key, b'[');
        for text in texts {
            self.comma();
            self.string(text.as_bytes());
        }
        self.close(b']');
    }

    pub(crate) fn integer(&mut self, key: &str, number: i64) {
        self.key(key);
        self.text.extend_from_slice(number.to_string().as_bytes());
    }

    pub(crate) fn number(&mut self, key: &str, number: f64) {
        self.key(key);
        if number.is_finite() {
            number::print(&mut self.text, number);
        } else {
            self.text.extend_from_slice(b"null");
        }
    }

    pub(crate) fn boolean(&mut self, key: &str, value: bool) {
        self.key(key);
        self.text
            .extend_from_slice(if value { b"true" } else { b"false" });
    }
}
