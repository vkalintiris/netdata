// SPDX-License-Identifier: GPL-3.0-or-later
//! Fields in the native format of the journal, which is also that of the Journal Export Format.

use std::borrow::Cow;
use std::sync::Once;

use memchr::{memchr, memchr_iter};

/// The name and value of a line `NAME=value`.
pub(crate) fn split_field(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = memchr(b'=', line)?;
    Some((line.get(..at)?, line.get(at + 1..)?))
}

/// Whether journald takes a field of this name: 1 to 64 of `A-Z 0-9 _`, no digit first. One leading `_` is taken by
/// a remote journal only. Names starting with `__` belong to the export format, which adds its own.
fn is_field_name(name: &[u8]) -> bool {
    matches!(name.len(), 1..=64)
        && !name.first().is_some_and(u8::is_ascii_digit)
        && !name.starts_with(b"__")
        && name
            .iter()
            .all(|&b| matches!(b, b'A'..=b'Z' | b'0'..=b'9' | b'_'))
}

/// Whether a line with this name may become a field: names that journald refuses are left out, and the first one
/// is reported. Some of them would even be read as more lines, or make a server refuse the whole upload.
pub(crate) fn usable_name(name: &[u8]) -> bool {
    static REPORTED: Once = Once::new();
    let usable = is_field_name(name);
    if !usable {
        REPORTED.call_once(|| {
            crate::complain!(
                "Ignoring fields with names that journald refuses, like '{}'.",
                name.escape_ascii()
            );
        });
    }
    usable
}

/// Where `text` first has `needle`, which is not empty.
fn find(text: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    // most values have no such byte at all, and they are short
    memchr_iter(first, text).find(|&at| text.get(at..).is_some_and(|t| t.starts_with(needle)))
}

/// `value` with every `newline` replaced by a real one. An empty `newline` stands for nothing.
pub(crate) fn with_newlines<'a>(value: &'a [u8], newline: &[u8]) -> Cow<'a, [u8]> {
    let Some(first) = find(value, newline) else {
        return Cow::Borrowed(value);
    };
    let mut out = Vec::with_capacity(value.len());
    let (mut rest, mut found) = (value, Some(first));
    while let Some(at) = found {
        out.extend_from_slice(rest.get(..at).unwrap_or_default());
        out.push(b'\n');
        rest = rest.get(at + newline.len()..).unwrap_or_default();
        found = find(rest, newline);
    }
    out.extend_from_slice(rest);
    Cow::Owned(out)
}

/// Appends one field. A value with newlines is preceded by its length instead of `=`.
pub(crate) fn push_field(out: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    out.extend_from_slice(name);
    if memchr(b'\n', value).is_some() {
        out.push(b'\n');
        out.extend_from_slice(&(value.len() as u64).to_le_bytes());
    } else {
        out.push(b'=');
    }
    out.extend_from_slice(value);
    out.push(b'\n');
}

fn push_input_field(out: &mut Vec<u8>, line: &[u8], name: &[u8], value: &[u8], newline: &[u8]) {
    match with_newlines(value, newline) {
        // nearly every line: it is already what is sent, and a line has no newline to look for
        Cow::Borrowed(_) => {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
        Cow::Owned(value) => push_field(out, name, &value),
    }
}

/// Appends the field of an input line, and says whether it did. A line without `=` is not one, and would make the
/// journal read what follows as a binary value: it is left out and reported.
pub(crate) fn push_line(out: &mut Vec<u8>, line: &[u8], newline: &[u8]) -> bool {
    match split_field(line) {
        Some((name, value)) if usable_name(name) => {
            push_input_field(out, line, name, value, newline);
            return true;
        }
        Some(_) => {}
        None => crate::complain!(
            "Line does not contain an = sign; ignoring it: {}",
            String::from_utf8_lossy(line)
        ),
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(line: &str, newline: &str) -> Vec<u8> {
        let mut out = Vec::new();
        push_line(&mut out, line.as_bytes(), newline.as_bytes());
        out
    }

    #[test]
    fn a_plain_field_stays_as_it_is() {
        assert_eq!(encoded("MESSAGE=a=b", "\\n"), b"MESSAGE=a=b\n");
        assert_eq!(encoded("A=", "\\n"), b"A=\n");
        assert_eq!(encoded("A=x\\ny", ""), b"A=x\\ny\n");
    }

    #[test]
    fn a_value_with_newlines_is_sent_with_its_length() {
        let mut expected = b"MESSAGE\n".to_vec();
        expected.extend_from_slice(&4u64.to_le_bytes());
        expected.extend_from_slice(b"a\n\nb\n");
        assert_eq!(encoded("MESSAGE=a\\n\\nb", "\\n"), expected);
        assert_eq!(encoded("MESSAGE=a--NL----NL--b", "--NL--"), expected);
    }

    #[test]
    fn the_newline_text_in_a_name_changes_nothing() {
        assert_eq!(encoded("AXB=c", "X"), b"AXB=c\n");
    }

    #[test]
    fn a_name_that_journald_refuses_is_left_out() {
        let long = "A".repeat(65);
        for name in [
            "",
            "lower",
            "Mixed",
            "A B",
            "A.B",
            "A-B",
            "\u{c9}",
            "1A",
            "__CURSOR",
            "__REALTIME_TIMESTAMP",
            "A\rB",
            "\t",
            "A\0",
            &long,
        ] {
            assert_eq!(encoded(&format!("{name}=a\\nb"), "\\n"), b"", "{name:?}");
        }
        for name in ["A", "A1_", "_HOSTNAME", &long[1..]] {
            let line = format!("{name}=1");
            assert_eq!(encoded(&line, "\\n"), format!("{line}\n").as_bytes());
        }
    }

    #[test]
    fn a_line_without_equals_is_left_out() {
        assert_eq!(encoded("garbage", "\\n"), b"");
    }
}
