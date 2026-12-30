// SPDX-License-Identifier: GPL-3.0-or-later
//! The JSON writer of the daemon (`buffer_json_*`). Its output is byte for byte that of the C daemon, including the
//! layout: four spaces of indentation, `"key":value` without a space, and arrays on one line unless asked.
//!
//! The writer does not validate the calls: members belong in objects, items in arrays.

use crate::cstr::until_nul;
use crate::number::{HEX_DIGITS, print_f64, print_i64, print_u64};
use crate::{datetime, duration, uuid};

/// Nesting limit (`BUFFER_JSON_MAX_DEPTH`).
pub const MAX_DEPTH: usize = 32;
/// Relative times above this are absolute timestamps (`API_RELATIVE_TIME_MAX`).
pub const RELATIVE_TIME_MAX: i64 = 3 * 365 * 86_400;
/// Longest quoting string (`BUFFER_QUOTE_MAX_SIZE`).
const QUOTE_MAX: usize = 7;

fn needs_escape(c: u8) -> bool {
    c < 0x20 || c == b'"' || c == b'\\'
}

/// How many bytes at the start go as they are.
fn plain_len(text: &[u8]) -> usize {
    // eight at a time, which the compiler does with one instruction for each test
    let skipped = text
        .as_chunks::<8>()
        .0
        .iter()
        .take_while(|chunk| !chunk.iter().fold(false, |any, &c| any | needs_escape(c)))
        .count()
        * 8;
    let rest = text.get(skipped..).unwrap_or_default();
    skipped
        + rest
            .iter()
            .position(|&c| needs_escape(c))
            .unwrap_or(rest.len())
}

/// Appends `text` escaped for the inside of a JSON string: `"`, `\` and control characters. Other bytes, UTF-8 or
/// not, are copied as they are.
pub fn escape_into(out: &mut Vec<u8>, text: impl AsRef<[u8]>) {
    let mut rest = text.as_ref();
    loop {
        // most bytes need nothing, and go in runs: answers are mostly strings
        let (run, others) = rest.split_at(plain_len(rest));
        out.extend_from_slice(run);
        let Some((&c, after)) = others.split_first() else {
            return;
        };
        match c {
            0 => return,
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            b'"' | b'\\' => out.extend_from_slice(&[b'\\', c]),
            _ => {
                out.extend_from_slice(b"\\u00");
                out.push(HEX_DIGITS[usize::from(c >> 4)]);
                out.push(HEX_DIGITS[usize::from(c & 0xf)]);
            }
        }
        rest = after;
    }
}

/// `BUFFER_JSON_OPTIONS`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct JsonOptions {
    /// No newlines and no indentation.
    pub minify: bool,
    /// Every array item on its own line. The closing `]` gets its own line even when minified.
    pub newline_on_array_items: bool,
}

impl JsonOptions {
    pub const MINIFY: Self = Self {
        minify: true,
        newline_on_array_items: false,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Object,
    Array,
}

#[derive(Clone, Copy)]
struct Node {
    kind: Kind,
    has_items: bool,
}

/// A JSON document being written into a byte buffer.
///
/// Opening more than [`MAX_DEPTH`] levels panics, as the C daemon aborts: the nesting of a response is fixed by
/// the code that writes it, never by its input.
#[derive(Clone)]
pub struct JsonWriter {
    out: Vec<u8>,
    key_quote: Vec<u8>,
    value_quote: Vec<u8>,
    /// The depth of the first level of this writer: the levels below belong to the document it is embedded in.
    base_depth: usize,
    stack: Vec<Node>,
    options: JsonOptions,
    anonymous: bool,
}

impl JsonWriter {
    /// A complete document: an anonymous object, quoted with `"`.
    pub fn new(options: JsonOptions) -> Self {
        Self::with(Vec::new(), "\"", "\"", 0, true, options)
    }

    /// `buffer_json_initialize()`. The document is appended to `out`. `depth` sets the indentation of a fragment
    /// that will be embedded in another document; without `anonymous_object` the braces are not written.
    pub fn with(
        mut out: Vec<u8>,
        key_quote: &str,
        value_quote: &str,
        depth: usize,
        anonymous_object: bool,
        options: JsonOptions,
    ) -> Self {
        assert!(depth < MAX_DEPTH, "JSON nesting is too deep");
        let quote = |q: &str| {
            until_nul(q.as_bytes())
                .iter()
                .copied()
                .take(QUOTE_MAX)
                .collect()
        };
        if anonymous_object {
            out.push(b'{');
        }
        Self {
            out,
            key_quote: quote(key_quote),
            value_quote: quote(value_quote),
            base_depth: depth,
            stack: vec![Node {
                kind: Kind::Object,
                has_items: false,
            }],
            options,
            anonymous: anonymous_object,
        }
    }

    pub fn options(&self) -> JsonOptions {
        self.options
    }

    /// The bytes written so far.
    pub fn as_bytes(&self) -> &[u8] {
        &self.out
    }

    /// `buffer_json_finalize()`: closes everything this writer opened and returns the buffer.
    pub fn finalize(mut self) -> Vec<u8> {
        while let Some(node) = self.stack.last() {
            match node.kind {
                Kind::Array => self.array_close(),
                Kind::Object if self.stack.len() == 1 && !self.anonymous => {
                    self.stack.pop();
                }
                Kind::Object => self.object_close(),
            }
        }
        if !self.options.minify {
            self.out.push(b'\n');
        }
        self.out
    }

    /// The buffer as it is, with whatever is still open left open.
    pub fn into_bytes(self) -> Vec<u8> {
        self.out
    }

    fn depth(&self) -> usize {
        self.base_depth + self.stack.len().saturating_sub(1)
    }

    fn push_level(&mut self, kind: Kind) {
        assert!(
            self.base_depth + self.stack.len() < MAX_DEPTH,
            "JSON nesting is too deep"
        );
        self.stack.push(Node {
            kind,
            has_items: false,
        });
    }

    fn newline(&mut self, levels: usize) {
        self.out.push(b'\n');
        self.out.resize(self.out.len() + levels * 4, b' ');
    }

    /// Writes what separates the next member or item from the previous one, and counts it.
    fn separate(&mut self) {
        let Some(&node) = self.stack.last() else {
            return;
        };
        if node.has_items {
            self.out.push(b',');
        }
        if !self.options.minify
            && (node.kind == Kind::Object || self.options.newline_on_array_items)
        {
            self.newline(self.depth() + 1);
        }
        self.mark();
    }

    fn mark(&mut self) {
        if let Some(node) = self.stack.last_mut() {
            node.has_items = true;
        }
    }

    fn key(&mut self, key: &[u8]) {
        self.separate();
        self.out.extend_from_slice(&self.key_quote);
        escape_into(&mut self.out, key);
        self.out.extend_from_slice(&self.key_quote);
        self.out.push(b':');
    }

    fn string_value(&mut self, value: Option<&[u8]>) {
        match value {
            Some(v) => {
                self.out.extend_from_slice(&self.value_quote);
                escape_into(&mut self.out, v);
                self.out.extend_from_slice(&self.value_quote);
            }
            None => self.null_value(),
        }
    }

    fn null_value(&mut self) {
        self.out.extend_from_slice(b"null");
    }

    fn bool_value(&mut self, value: bool) {
        self.out
            .extend_from_slice(if value { b"true" } else { b"false" });
    }

    // ------------------------------------------------------------------------
    // containers

    pub fn member_add_object(&mut self, key: impl AsRef<[u8]>) {
        self.key(key.as_ref());
        self.out.push(b'{');
        self.push_level(Kind::Object);
    }

    pub fn member_add_array(&mut self, key: impl AsRef<[u8]>) {
        self.key(key.as_ref());
        self.out.push(b'[');
        self.push_level(Kind::Array);
    }

    /// An array without a key (`buffer_json_member_add_array()` with a NULL key).
    pub fn member_add_anonymous_array(&mut self) {
        self.separate();
        self.out.push(b'[');
        self.push_level(Kind::Array);
    }

    pub fn add_array_item_object(&mut self) {
        self.separate();
        self.out.push(b'{');
        self.push_level(Kind::Object);
    }

    /// An array inside an array starts on its own line unless minified.
    pub fn add_array_item_array(&mut self) {
        match self.stack.last() {
            Some(&Node {
                kind: Kind::Array,
                has_items,
            }) if !self.options.minify => {
                if has_items {
                    self.out.push(b',');
                }
                self.newline(self.depth() + 1);
                self.mark();
            }
            _ => self.separate(),
        }
        self.out.push(b'[');
        self.push_level(Kind::Array);
    }

    pub fn object_close(&mut self) {
        if !self.options.minify {
            self.newline(self.depth());
        }
        self.out.push(b'}');
        self.stack.pop();
    }

    pub fn array_close(&mut self) {
        if self.options.newline_on_array_items {
            self.newline(self.depth());
        }
        self.out.push(b']');
        self.stack.pop();
    }

    // ------------------------------------------------------------------------
    // object members

    pub fn member_add_string(&mut self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) {
        self.key(key.as_ref());
        self.string_value(Some(value.as_ref()));
    }

    /// A string, or `null` for `None`.
    pub fn member_add_string_opt<V: AsRef<[u8]>>(
        &mut self,
        key: impl AsRef<[u8]>,
        value: Option<V>,
    ) {
        self.key(key.as_ref());
        self.string_value(value.as_ref().map(AsRef::as_ref));
    }

    /// Nothing at all for an absent or empty string.
    pub fn member_add_string_or_omit<V: AsRef<[u8]>>(
        &mut self,
        key: impl AsRef<[u8]>,
        value: Option<V>,
    ) {
        if let Some(v) = value
            && !until_nul(v.as_ref()).is_empty()
        {
            self.member_add_string(key, v);
        }
    }

    /// `""` for an absent string.
    pub fn member_add_string_or_empty<V: AsRef<[u8]>>(
        &mut self,
        key: impl AsRef<[u8]>,
        value: Option<V>,
    ) {
        self.key(key.as_ref());
        self.string_value(Some(value.as_ref().map_or(&b""[..], AsRef::as_ref)));
    }

    pub fn member_add_null(&mut self, key: impl AsRef<[u8]>) {
        self.key(key.as_ref());
        self.null_value();
    }

    pub fn member_add_boolean(&mut self, key: impl AsRef<[u8]>, value: bool) {
        self.key(key.as_ref());
        self.bool_value(value);
    }

    pub fn member_add_uint64(&mut self, key: impl AsRef<[u8]>, value: u64) {
        self.key(key.as_ref());
        print_u64(&mut self.out, value);
    }

    pub fn member_add_int64(&mut self, key: impl AsRef<[u8]>, value: i64) {
        self.key(key.as_ref());
        print_i64(&mut self.out, value);
    }

    /// `null` for NaN and infinity.
    pub fn member_add_double(&mut self, key: impl AsRef<[u8]>, value: f64) {
        self.key(key.as_ref());
        print_f64(&mut self.out, value);
    }

    /// Writes the key and the colon; the caller appends a raw JSON value with [`JsonWriter::raw`].
    pub fn member_add_key_only(&mut self, key: impl AsRef<[u8]>) {
        self.key(key.as_ref());
    }

    /// Appends bytes as they are.
    pub fn raw(&mut self, bytes: impl AsRef<[u8]>) {
        self.out.extend_from_slice(bytes.as_ref());
    }

    pub fn member_add_time_t(&mut self, key: impl AsRef<[u8]>, value: i64) {
        self.member_add_int64(key, value);
    }

    /// With `rfc3339`, an absolute time is written as a date and zero as `null`; relative times stay numbers.
    pub fn member_add_time_t_formatted(
        &mut self,
        key: impl AsRef<[u8]>,
        value: i64,
        rfc3339: bool,
    ) {
        if rfc3339 && value == 0 {
            self.member_add_null(key);
        } else if rfc3339 && value > RELATIVE_TIME_MAX {
            self.member_add_datetime_rfc3339(key, (value as u64).wrapping_mul(1_000_000), true);
        } else {
            self.member_add_time_t(key, value);
        }
    }

    /// A date with two fractional digits, omitted when the fraction is zero.
    pub fn member_add_datetime_rfc3339(&mut self, key: impl AsRef<[u8]>, usec: u64, utc: bool) {
        self.member_add_string(key, datetime::rfc3339(usec, 2, utc));
    }

    /// A duration in microseconds, as `1d 2h 3s`; zero is `off`.
    pub fn member_add_duration_ut(&mut self, key: impl AsRef<[u8]>, usec: i64) {
        let text = duration::format(usec, "us", true).unwrap_or_default();
        self.member_add_string(key, text);
    }

    /// The UUID, or `null` when it is absent or all zeroes.
    pub fn member_add_uuid(&mut self, key: impl AsRef<[u8]>, value: Option<&uuid::Uuid>) {
        self.key(key.as_ref());
        self.uuid_value(value, uuid::unparse_lower);
    }

    /// The UUID without hyphens, or `null`.
    pub fn member_add_uuid_compact(&mut self, key: impl AsRef<[u8]>, value: Option<&uuid::Uuid>) {
        self.key(key.as_ref());
        self.uuid_value(value, uuid::unparse_lower_compact);
    }

    fn uuid_value(&mut self, value: Option<&uuid::Uuid>, unparse: fn(&uuid::Uuid) -> String) {
        let text = value.filter(|u| !uuid::is_null(u)).map(unparse);
        self.string_value(text.as_deref().map(str::as_bytes));
    }

    // ------------------------------------------------------------------------
    // array items

    pub fn add_array_item_string(&mut self, value: impl AsRef<[u8]>) {
        self.separate();
        self.string_value(Some(value.as_ref()));
    }

    /// A string, or `null` for `None`.
    pub fn add_array_item_string_opt<V: AsRef<[u8]>>(&mut self, value: Option<V>) {
        self.separate();
        self.string_value(value.as_ref().map(AsRef::as_ref));
    }

    pub fn add_array_item_null(&mut self) {
        self.separate();
        self.null_value();
    }

    pub fn add_array_item_uuid(&mut self, value: Option<&uuid::Uuid>) {
        self.separate();
        self.uuid_value(value, uuid::unparse_lower);
    }

    pub fn add_array_item_uuid_compact(&mut self, value: Option<&uuid::Uuid>) {
        self.separate();
        self.uuid_value(value, uuid::unparse_lower_compact);
    }

    /// `null` for NaN and infinity.
    pub fn add_array_item_double(&mut self, value: f64) {
        self.separate();
        print_f64(&mut self.out, value);
    }

    pub fn add_array_item_int64(&mut self, value: i64) {
        self.separate();
        print_i64(&mut self.out, value);
    }

    pub fn add_array_item_uint64(&mut self, value: u64) {
        self.separate();
        print_u64(&mut self.out, value);
    }

    pub fn add_array_item_boolean(&mut self, value: bool) {
        self.separate();
        self.bool_value(value);
    }

    pub fn add_array_item_time_t(&mut self, value: i64) {
        self.add_array_item_int64(value);
    }

    /// Seconds written as milliseconds, by appending `000`.
    pub fn add_array_item_time_ms(&mut self, value: i64) {
        self.add_array_item_int64(value);
        self.out.extend_from_slice(b"000");
    }

    pub fn add_array_item_time_t_formatted(&mut self, value: i64, rfc3339: bool) {
        if rfc3339 && value == 0 {
            self.add_array_item_null();
        } else if rfc3339 && value > RELATIVE_TIME_MAX {
            self.add_array_item_datetime_rfc3339((value as u64).wrapping_mul(1_000_000), true);
        } else {
            self.add_array_item_time_t(value);
        }
    }

    pub fn add_array_item_datetime_rfc3339(&mut self, usec: u64, utc: bool) {
        self.add_array_item_string(datetime::rfc3339(usec, 2, utc));
    }
}

#[cfg(test)]
mod tests;
