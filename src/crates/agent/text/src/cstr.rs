// SPDX-License-Identifier: GPL-3.0-or-later
//! The few C string and character rules the formats depend on. The daemon runs in the C locale.

/// The part of `s` that C would see as the string.
pub(crate) fn until_nul(s: &[u8]) -> &[u8] {
    match s.iter().position(|&b| b == 0) {
        Some(n) => &s[..n],
        None => s,
    }
}

/// The byte at `i`, or the terminating NUL past the end.
pub(crate) fn at(s: &[u8], i: usize) -> u8 {
    s.get(i).copied().unwrap_or(0)
}

/// `isspace()`: unlike `u8::is_ascii_whitespace`, it includes the vertical tab.
pub(crate) fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

pub(crate) fn skip_spaces(s: &[u8], mut i: usize) -> usize {
    while is_space(at(s, i)) {
        i += 1;
    }
    i
}
