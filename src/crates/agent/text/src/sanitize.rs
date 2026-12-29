// SPDX-License-Identifier: GPL-3.0-or-later
//! The sanitizers of names, labels and other strings that arrive from collectors, children and users.
//!
//! All of them turn control characters into spaces, keep one space of a run, trim, and replace characters by a
//! table of their own. A `size` is the size of the C destination buffer: the result has at most `size - 1` bytes.

use crate::cstr::{at, is_space, until_nul};

/// What each input byte becomes.
pub type CharMap = [u8; 256];

/// The longest health variable name (`RRDVAR_MAX_LENGTH`).
pub const VARIABLE_NAME_MAX: usize = 1024;

/// Printable ASCII maps to itself, everything else to a space, and then the replacements apply.
const fn map(replace: &[(u8, u8)]) -> CharMap {
    let mut m = [b' '; 256];
    let mut c = 32;
    while c < 127 {
        m[c] = c as u8;
        c += 1;
    }
    m[0] = 0;
    let mut i = 0;
    while i < replace.len() {
        m[replace[i].0 as usize] = replace[i].1;
        i += 1;
    }
    m
}

/// Units, titles, families, contexts and plugin names (`rrd_string_allowed_chars`).
pub static RRD_STRING: CharMap = map(&[(b'"', b'\''), (b'\\', b'/')]);

/// Chart and dimension ids and names (`chart_names_allowed_chars`).
pub static CHART_NAME: CharMap = map(&[
    (b'"', b'_'),
    (b'$', b'_'),
    (b'%', b'_'),
    (b'&', b'_'),
    (b'\'', b'_'),
    (b'*', b'_'),
    (b'+', b'_'),
    (b',', b'.'),
    (b'=', b'_'),
    (b'?', b'_'),
    (b'@', b'_'),
    (b'\\', b'/'),
    (b'^', b'_'),
    (b'`', b'_'),
    (b'|', b'_'),
]);

static FUNCTION_NAME: CharMap = map(&[(b'"', b'\'')]);

static EXTERNAL_PLUGINS: CharMap = map(&[
    (b'!', b'_'),
    (b'"', b'_'),
    (b'\'', b'_'),
    (b'=', b'_'),
    (b'\\', b'/'),
    (b'`', b'_'),
    (b'|', b'_'),
]);

const LABEL_VALUE_REPLACEMENTS: [(u8, u8); 20] = [
    (b'!', b'_'),
    (b'"', b'_'),
    (b'#', b'_'),
    (b'$', b'_'),
    (b'%', b'_'),
    (b'&', b'_'),
    (b'\'', b'_'),
    (b'*', b'_'),
    (b',', b'.'),
    (b';', b':'),
    (b'<', b'_'),
    (b'=', b':'),
    (b'>', b'_'),
    (b'?', b'_'),
    (b'\\', b'/'),
    (b'^', b'_'),
    (b'`', b'_'),
    (b'{', b'_'),
    (b'|', b'_'),
    (b'}', b'_'),
];

static LABEL_VALUE: CharMap = {
    let mut m = map(&LABEL_VALUE_REPLACEMENTS);
    m[b'~' as usize] = b'_';
    m
};

static LABEL_NAME: CharMap = {
    let mut m = map(&LABEL_VALUE_REPLACEMENTS);
    let underscored = b"~=:+;@()";
    let mut i = 0;
    while i < underscored.len() {
        m[underscored[i] as usize] = b'_';
        i += 1;
    }
    m
};

static PROMETHEUS_LABEL_NAME: CharMap = {
    let mut m = [b'_'; 256];
    let mut c = 1;
    while c < 128 {
        if (c as u8).is_ascii_alphanumeric() || c as u8 == b':' {
            m[c] = c as u8;
        }
        c += 1;
    }
    m[0] = 0;
    m
};

/// The result of [`text_sanitize`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sanitized {
    pub text: Vec<u8>,
    /// The count of characters, a multibyte sequence being one.
    pub characters: usize,
}

fn is_start_byte(c: u8) -> bool {
    c >= 0xc0
}

fn is_continuation(c: u8) -> bool {
    c & 0xc0 == 0x80
}

fn push_hex(out: &mut Vec<u8>, c: u8, end: usize) {
    if out.len() + 1 < end {
        out.extend_from_slice(&[
            b"0123456789abcdef"[usize::from(c >> 4)],
            b"0123456789abcdef"[usize::from(c & 0xf)],
        ]);
    }
}

fn or_empty(empty: &[u8], size: usize) -> Sanitized {
    let text = empty[..empty.len().min(size - 1)].to_vec();
    let characters = text.len();
    Sanitized { text, characters }
}

/// `text_sanitize()`. With `utf`, well formed multibyte sequences are kept and broken ones are written in hex;
/// without it, each becomes `_`. A result of only underscores counts as empty, and `empty` replaces an empty one.
pub fn text_sanitize(
    src: impl AsRef<[u8]>,
    size: usize,
    map: &CharMap,
    utf: bool,
    empty: &str,
) -> Sanitized {
    let src = until_nul(src.as_ref());
    if size == 0 {
        return Sanitized {
            text: Vec::new(),
            characters: 0,
        };
    }
    let empty = empty.as_bytes();

    // leading spaces and non-printable ASCII
    let mut s = 0;
    while s < src.len() && src[s] < 0x80 && (is_space(src[s]) || !(0x20..0x7f).contains(&src[s])) {
        s += 1;
    }
    if s == src.len() {
        return or_empty(empty, size);
    }

    let end = size - 1;
    let mut out = Vec::with_capacity(src.len().min(end));
    let mut after_space = true;
    let mut characters = 0;

    while s < src.len() && out.len() < end {
        let c = src[s];

        if is_start_byte(c) {
            let length = match c {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            let valid = length > 1 && (1..length).all(|i| is_continuation(at(src, s + i)));

            if utf && valid && out.len() + length <= end {
                out.extend_from_slice(&src[s..s + length]);
                s += length;
            } else {
                if utf {
                    push_hex(&mut out, c, end);
                } else {
                    out.push(b'_');
                }
                s += 1;
                while is_continuation(at(src, s)) {
                    if utf {
                        push_hex(&mut out, src[s], end);
                    }
                    s += 1;
                }
            }
            after_space = false;
            characters += 1;
            continue;
        }

        let c = map[usize::from(c)];
        if c != b' ' || !after_space {
            out.push(c);
            characters += 1;
        }
        after_space = c == b' ';
        s += 1;
    }

    while out.last() == Some(&b' ') {
        out.pop();
        characters -= 1;
    }

    if out.iter().all(|&c| c == b'_') {
        return or_empty(empty, size);
    }
    // a map may produce NUL only for NUL, which the input cannot hold
    Sanitized {
        text: out,
        characters,
    }
}

fn underscore_spaces(mut text: Vec<u8>) -> Vec<u8> {
    for c in &mut text {
        if *c == b' ' {
            *c = b'_';
        }
    }
    text
}

/// A chart or dimension id or name (`netdata_fix_chart_id()`, `netdata_fix_chart_name()`,
/// `rrdset_strncpyz_name()`). The first two work in place: their `size` is the input length plus one.
pub fn chart_name(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    let mut text = underscore_spaces(text_sanitize(src, size, &CHART_NAME, true, "").text);
    if let Some(first) = text.first_mut()
        && *first == b'!'
    {
        *first = b'_';
    }
    text
}

/// [`chart_name`] bounded by the length of the input, as the in-place C functions are.
pub fn fix_chart_name(src: impl AsRef<[u8]>) -> Vec<u8> {
    let src = until_nul(src.as_ref());
    chart_name(src, src.len() + 1)
}

/// `rrdvar_fix_name()`: a health variable name, and whether it differs from the input.
pub fn variable_name(src: impl AsRef<[u8]>) -> (Vec<u8>, bool) {
    let src = until_nul(src.as_ref());
    let length = src.len().min(VARIABLE_NAME_MAX);
    // the output is bounded, but the whole input is read
    let text = chart_name(src, length + 1);
    let changed = text != src;
    (text, changed)
}

/// `is_netdata_api_valid_character()`.
pub fn is_api_valid_character(c: u8) -> bool {
    c >= 0x80 || (CHART_NAME[usize::from(c)] == c && c != b' ' && c != b'!')
}

/// `rrdlabels_sanitize_name()`.
pub fn label_name(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    underscore_spaces(text_sanitize(src, size, &LABEL_NAME, false, "").text)
}

/// `rrdlabels_sanitize_value()`: an empty value is `[none]`.
pub fn label_value(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    text_sanitize(src, size, &LABEL_VALUE, true, "[none]").text
}

/// `prometheus_rrdlabels_sanitize_name()`.
pub fn prometheus_label_name(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    text_sanitize(src, size, &PROMETHEUS_LABEL_NAME, false, "").text
}

/// `nrpc_sanitize_name()`: the name of a Function.
pub fn function_name(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    text_sanitize(src, size, &FUNCTION_NAME, true, "").text
}

/// `external_plugins_sanitize()`: a word sent over the plugins protocol.
pub fn external_plugins(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    text_sanitize(src, size, &EXTERNAL_PLUGINS, true, "").text
}

/// `sanitize_json_string()`: quotes and backslashes are escaped, and control characters below 0x1F, as well as
/// every byte above 0x7F (`char` is signed in the C build), become `_`.
pub fn json_string(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut left = size;
    for &c in until_nul(src.as_ref()) {
        if left <= 1 {
            break;
        }
        if !(0x1f..0x80).contains(&c) {
            out.push(b'_');
            left -= 1;
        } else if c == b'\\' || c == b'"' {
            out.extend_from_slice(&[b'\\', c]);
            left = left.saturating_sub(2);
        } else {
            out.push(c);
            left -= 1;
        }
    }
    out
}

/// `json_escape_string()`: only quotes and backslashes are escaped, and an escape is never cut in half.
pub fn json_escape_string(src: impl AsRef<[u8]>, size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let end = size.saturating_sub(1);
    for &c in until_nul(src.as_ref()) {
        if out.len() >= end {
            break;
        }
        if c == b'\\' || c == b'"' {
            if out.len() + 1 >= end {
                break;
            }
            out.push(b'\\');
        }
        out.push(c);
    }
    out
}

/// `sanitize_command_argument_string()`: an argument for a shell command between single quotes. `None` when it does
/// not fit in `size`.
pub fn command_argument(src: impl AsRef<[u8]>, size: usize) -> Option<Vec<u8>> {
    let src = until_nul(src.as_ref());
    let start = src.iter().position(|&c| c != b'-').unwrap_or(src.len());
    let mut out = Vec::new();
    let mut left = size;
    for &c in &src[start..] {
        if left < 1 {
            return None;
        }
        if c.is_ascii_control() || c == b'$' {
            out.push(b'_');
            left -= 1;
        } else if c == b'\'' || c == b'`' {
            if left < 4 {
                return None;
            }
            out.extend_from_slice(b"'\\''");
            left -= 4;
        } else {
            out.push(c);
            left -= 1;
        }
    }
    (left > 0).then_some(out)
}

/// `buffer_strcat_htmlescape()`.
pub fn html_escape_into(out: &mut Vec<u8>, src: impl AsRef<[u8]>) {
    for &c in until_nul(src.as_ref()) {
        match c {
            b'&' => out.extend_from_slice(b"&amp;"),
            b'<' => out.extend_from_slice(b"&lt;"),
            b'>' => out.extend_from_slice(b"&gt;"),
            b'"' => out.extend_from_slice(b"&quot;"),
            b'/' => out.extend_from_slice(b"&#x2F;"),
            b'\'' => out.extend_from_slice(b"&#x27;"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests;
