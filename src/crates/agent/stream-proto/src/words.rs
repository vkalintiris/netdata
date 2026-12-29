// SPDX-License-Identifier: GPL-3.0-or-later
//! `quoted_strings_splitter()` with the whitespace map of C.

use std::borrow::Cow;

/// The most words of a line the daemon looks at.
pub(crate) const MAX_WORDS: usize = 30;

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// Splits `line` into at most `max` words. A quote at the start of a word keeps spaces in it. A closing quote turns
/// into a space, so quoted text with more quotes splits as in C. A backslash protects the next byte and stays.
pub(crate) fn split(line: &str, max: usize) -> Vec<Cow<'_, str>> {
    let mut text = line.as_bytes().to_vec();
    let mut ranges = Vec::new();
    let mut quote = 0u8;
    let mut at = text.iter().take_while(|c| is_space(**c)).count();

    if at == text.len() || max == 0 {
        return Vec::new();
    }
    if matches!(text[at], b'\'' | b'"') {
        quote = text[at];
        at += 1;
    }
    let mut start = at;
    let mut open = true;

    while at < text.len() {
        let c = text[at];
        if c == b'\\' && at + 1 < text.len() {
            at += 2;
        } else if quote != 0 && c == quote {
            quote = 0;
            text[at] = b' ';
        } else if quote == 0 && is_space(c) {
            ranges.push(start..at);
            open = false;
            at += 1;
            while at < text.len() && is_space(text[at]) {
                at += 1;
            }
            if at < text.len() && matches!(text[at], b'\'' | b'"') {
                quote = text[at];
                at += 1;
            }
            if at == text.len() || ranges.len() == max {
                break;
            }
            start = at;
            open = true;
        } else {
            at += 1;
        }
    }
    if open && ranges.len() < max {
        ranges.push(start..text.len());
    }

    // Every byte written above is ASCII replacing ASCII, and words end next to ASCII bytes, so slices stay UTF-8. A
    // backslash can protect the first byte of a longer character only, which leaves the character whole.
    ranges
        .into_iter()
        .map(|r| {
            if text[r.clone()] == line.as_bytes()[r.clone()] {
                Cow::Borrowed(&line[r])
            } else {
                Cow::Owned(String::from_utf8_lossy(&text[r]).into_owned())
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_escapes() {
        assert_eq!(split("  A \"b c\" 'd'  e ", 30), ["A", "b c", "d", "e"]);
        assert_eq!(split("a\\ b c", 30), ["a\\ b", "c"]);
        assert_eq!(split("a b c", 2), ["a", "b"]);
        assert!(split("   ", 30).is_empty());
    }
}
