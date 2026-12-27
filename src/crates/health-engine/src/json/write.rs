// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON as the buffers of C write it.

use std::io::Write as _;

use crate::definition::uuid;
use crate::number;

/// Takes a text piece by piece, so that a long answer is never in memory twice.
pub type Sink<'a> = dyn FnMut(&[u8]) + 'a;

/// The size of a piece, or a little more. In a test a piece can end at any place where one may.
const PIECE: usize = if cfg!(test) { 1 } else { 64 * 1024 };

#[derive(Default)]
pub(crate) struct Json<'a> {
    text: Vec<u8>,
    /// Takes the text whenever a piece is complete, if there is one.
    sink: Option<&'a mut Sink<'a>>,
    /// Each member of an object in a line of its own.
    has_lines: bool,
    /// How many objects and lists are open.
    depth: usize,
}

impl<'a> Json<'a> {
    pub(crate) fn with_lines() -> Self {
        Self {
            has_lines: true,
            ..Self::default()
        }
    }

    /// The same, for a text that goes to `sink`.
    pub(crate) fn to(sink: &'a mut Sink<'a>) -> Self {
        Self {
            sink: Some(sink),
            ..Self::with_lines()
        }
    }

    /// Ends a text that went to a sink.
    pub(crate) fn end(mut self) {
        self.last_line();
        if let Some(sink) = self.sink {
            sink(&self.text);
        }
    }

    pub(crate) fn into_text(mut self) -> Vec<u8> {
        self.last_line();
        self.text
    }

    fn last_line(&mut self) {
        if self.has_lines {
            self.text.push(b'\n');
        }
    }

    /// Begins a text that is a list, in a line of its own as if it was a member of an object.
    pub(crate) fn begin_indented(&mut self) {
        self.depth = 1;
        self.line();
        self.begin(b'[');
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
    pub(crate) fn open(&mut self, key: impl AsRef<[u8]>, bracket: u8) {
        self.key(key);
        self.begin(bracket);
    }

    pub(crate) fn close(&mut self, bracket: u8) {
        self.depth -= 1;
        if bracket == b'}' {
            self.line();
        }
        self.text.push(bracket);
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
        // something always comes after this, so the next comma has a byte to look at
        if let Some(sink) = &mut self.sink
            && self.text.len() >= PIECE
        {
            sink(&self.text);
            self.text.clear();
        }
    }

    fn key(&mut self, key: impl AsRef<[u8]>) {
        self.comma();
        self.line();
        self.string(key.as_ref());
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

    pub(crate) fn integer(&mut self, key: &str, number: impl Into<i64>) {
        self.key(key);
        write!(self.text, "{}", number.into()).expect("a vector takes all");
    }

    pub(crate) fn unsigned(&mut self, key: &str, number: u64) {
        self.key(key);
        write!(self.text, "{number}").expect("a vector takes all");
    }

    /// With six digits after the point, also if they are zeros.
    pub(crate) fn number_of_six(&mut self, key: &str, number: f32) {
        self.key(key);
        write!(self.text, "{number:.6}").expect("a vector takes all");
    }

    /// `null` if it is not finite.
    pub(crate) fn number(&mut self, key: &str, number: f64) {
        self.key(key);
        if number.is_finite() {
            number::print(&mut self.text, number);
        } else {
            self.text.extend_from_slice(b"null");
        }
    }

    pub(crate) fn null(&mut self, key: &str) {
        self.key(key);
        self.text.extend_from_slice(b"null");
    }

    pub(crate) fn uuid(&mut self, key: &str, id: [u8; 16]) {
        self.text(key, uuid(id));
    }

    pub(crate) fn boolean(&mut self, key: &str, value: bool) {
        self.key(key);
        self.text
            .extend_from_slice(if value { b"true" } else { b"false" });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(json: &mut Json<'_>) {
        json.begin(b'{');
        json.text("text", "a \"{\" \n");
        json.open("empty", b'{');
        json.close(b'}');
        json.open("list", b'[');
        for number in [1, 2] {
            json.item(b'{');
            json.integer("id", number);
            json.number_of_six("float", 1.5);
            json.close(b'}');
        }
        json.close(b']');
        json.texts("names", ["[", "b"].into_iter());
        json.null("none");
        json.close(b'}');
    }

    #[test]
    fn pieces_make_the_same_text() {
        let mut whole = Json::with_lines();
        write(&mut whole);

        let mut pieces = Vec::new();
        let mut sink = |text: &[u8]| pieces.push(text.to_vec());
        let mut json = Json::to(&mut sink);
        write(&mut json);
        json.end();

        assert!(pieces.len() > 10, "{}", pieces.len());
        assert_eq!(pieces.concat(), whole.into_text());
    }

    #[test]
    fn lines() {
        let mut json = Json::with_lines();
        write(&mut json);
        let expected = r#"{
    "text":"a \"{\" \n",
    "empty":{
    },
    "list":[{
            "id":1,
            "float":1.500000
        },{
            "id":2,
            "float":1.500000
        }],
    "names":["[","b"],
    "none":null
}
"#;
        assert_eq!(json.into_text(), expected.as_bytes());

        let mut json = Json::with_lines();
        json.begin_indented();
        json.item(b'{');
        json.unsigned("id", u64::MAX);
        json.close(b'}');
        json.close(b']');
        let expected = r#"
    [{
            "id":18446744073709551615
        }]
"#;
        assert_eq!(json.into_text(), expected.as_bytes());
    }
}
