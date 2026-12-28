// SPDX-License-Identifier: GPL-3.0-or-later
//! JSON as the buffers of C write it.

use std::io::Write as _;

use crate::definition::uuid;
use crate::number;
use crate::time;

/// Takes a text piece by piece, so that a long answer is never in memory twice.
pub type Sink<'a> = dyn FnMut(&[u8]) + 'a;

/// The size of a piece, or a little more. In a test a piece can end at any place where one may.
pub(crate) const PIECE: usize = if cfg!(test) { 1 } else { 64 * 1024 };

/// Where in a text of somebody else members of an object are written.
#[derive(Clone, Copy)]
pub struct Place {
    /// How many objects and lists are open there.
    pub depth: usize,
    /// The object has members already.
    pub has_members: bool,
    /// Each member is in a line of its own.
    pub has_lines: bool,
}

#[derive(Default)]
pub(crate) struct Json<'a> {
    text: Vec<u8>,
    /// Takes the text whenever a piece is complete, if there is one.
    sink: Option<&'a mut Sink<'a>>,
    /// Each member of an object in a line of its own.
    has_lines: bool,
    /// How many objects and lists are open.
    depth: usize,
    /// Something is before `text` that the first member needs a comma after.
    has_members: bool,
    /// How many were open when the outermost row began, which is open now, and that one.
    row: Option<usize>,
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

    /// Members of an object that somebody else has begun, and ends.
    pub(crate) fn inside(place: Place, sink: &'a mut Sink<'a>) -> Self {
        Self {
            // enough for the alerts of a chart: an answer about charts asks for each of them
            text: Vec::with_capacity(1024),
            sink: Some(sink),
            has_lines: place.has_lines,
            depth: place.depth,
            has_members: place.has_members,
            ..Self::default()
        }
    }

    /// Items of a list that is written later, see `take` and `written_items`.
    pub(crate) fn part(place: Place) -> Self {
        Self {
            has_lines: place.has_lines,
            depth: place.depth,
            has_members: place.has_members,
            ..Self::default()
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.text.len()
    }

    /// Ends a text that went to a sink.
    pub(crate) fn end(mut self) {
        self.last_line();
        self.end_members();
    }

    /// Ends what `inside` began.
    pub(crate) fn end_members(self) {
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

    /// Begins a list in a list. All that is written until its end is without its key.
    pub(crate) fn row(&mut self) {
        self.comma();
        self.line();
        self.begin(b'[');
        self.row.get_or_insert(self.depth);
    }

    pub(crate) fn close(&mut self, bracket: u8) {
        if self.row == Some(self.depth) {
            self.row = None;
        }
        self.depth -= 1;
        if bracket == b'}' {
            self.line();
        }
        self.text.push(bracket);
    }

    /// Gives away the text so far, and goes on as if it was still there.
    pub(crate) fn take(&mut self) -> Vec<u8> {
        self.has_members |= !self.text.is_empty();
        std::mem::take(&mut self.text)
    }

    /// The items of the list that has just begun, as they were written. Each piece is freed when it is passed on.
    pub(crate) fn written_items(&mut self, pieces: Vec<Vec<u8>>) {
        for piece in pieces {
            match &mut self.sink {
                Some(sink) => {
                    sink(&self.text);
                    self.text.clear();
                    sink(&piece);
                }
                None => self.text.extend(piece),
            }
        }
    }

    fn line(&mut self) {
        if self.has_lines {
            self.text.push(b'\n');
            self.text.resize(self.text.len() + self.depth * 4, b' ');
        }
    }

    fn comma(&mut self) {
        let last = self.text.last();
        if last.map_or(self.has_members, |last| !b"{[".contains(last)) {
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
        if self.row.is_some() {
            return;
        }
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

    pub(crate) fn texts(&mut self, key: &str, texts: impl Iterator<Item = impl AsRef<[u8]>>) {
        self.open(key, b'[');
        for text in texts {
            self.comma();
            self.string(text.as_ref());
        }
        self.close(b']');
    }

    pub(crate) fn unsigneds(&mut self, key: &str, numbers: &[usize]) {
        self.open(key, b'[');
        for number in numbers {
            self.comma();
            write!(self.text, "{number}").expect("a vector takes all");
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

    pub(crate) fn text_or_null(&mut self, key: &str, text: Option<impl AsRef<[u8]>>) {
        match text {
            Some(text) => self.text(key, text),
            None => self.null(key),
        }
    }

    /// In the form of RFC 3339, 0 is `null`, and a small number stays one: it is seconds from now.
    pub(crate) fn time(&mut self, key: &str, seconds: i64, is_rfc3339: bool) {
        /// Three years.
        const MOST_FROM_NOW: i64 = 3 * 365 * 86_400;

        if is_rfc3339 && seconds == 0 {
            self.null(key);
        } else if is_rfc3339 && seconds > MOST_FROM_NOW {
            self.text(key, time::rfc3339(seconds));
        } else {
            self.integer(key, seconds);
        }
    }

    /// `null` if it is all zeros.
    pub(crate) fn uuid_or_null(&mut self, key: &str, id: [u8; 16]) {
        self.text_or_null(key, (id != [0; 16]).then(|| uuid(id)));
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

    #[test]
    fn rows() {
        let row = |json: &mut Json<'_>, name| {
            json.row();
            json.text("name", name);
            json.null("none");
            json.row();
            json.integer("one", 1);
            json.close(b']');
            json.unsigned("two", 2);
            json.close(b']');
        };
        let place = Place {
            depth: 2,
            has_members: false,
            has_lines: true,
        };
        let mut part = Json::part(place);
        row(&mut part, "a");
        let first = part.take();
        assert_eq!(part.len(), 0);
        row(&mut part, "b");

        let mut json = Json::with_lines();
        json.begin(b'{');
        json.open("rows", b'[');
        json.written_items(vec![first, part.take(), part.take()]);
        json.close(b']');
        json.integer("key", 3);
        json.close(b'}');
        let expected = r#"{
    "rows":[
        ["a",null,
            [1],2],
        ["b",null,
            [1],2]],
    "key":3
}
"#;
        let text = json.into_text();
        assert_eq!(String::from_utf8_lossy(&text), expected);
    }
}
