// SPDX-License-Identifier: GPL-3.0-or-later
//! `str2ndd()` of `libnetdata/inlined.h`. A correctly rounded parser gives other last digits, so it is not used.

pub(crate) fn is_space(c: u8) -> bool {
    // isspace() of the C locale, which unlike is_ascii_whitespace() includes the vertical tab
    matches!(c, b' ' | b'\t'..=b'\r')
}

pub(crate) fn skip_spaces(text: &[u8]) -> &[u8] {
    let start = text.iter().position(|&c| !is_space(c));
    start.map_or(&[], |start| &text[start..])
}

/// The number formed by the digits after any spaces, and how many digits there are. The spaces are not counted,
/// so the caller advances short of the digits' end when there were any, as C does.
fn digits(text: &[u8]) -> (f64, usize) {
    let text = skip_spaces(text);
    let mut at = 0;
    let mut number = 0.0;
    while text.get(at).is_some_and(u8::is_ascii_digit) {
        let (mut chunk, mut length) = (0u64, 0u32);
        while chunk < u64::MAX / 10 {
            match text.get(at) {
                Some(&c) if c.is_ascii_digit() => chunk = chunk * 10 + u64::from(c - b'0'),
                _ => break,
            }
            at += 1;
            length += 1;
        }
        number = number * 10f64.powf(f64::from(length)) + chunk as f64;
    }
    (number, at)
}

/// The number at the start of `text` and the bytes it takes.
pub(crate) fn str2ndd(text: &[u8]) -> (f64, usize) {
    let mut rest = skip_spaces(text);
    let skipped = text.len() - rest.len();
    let mut sign = 1.0;

    match rest {
        [b'-', tail @ ..] => {
            sign = -1.0;
            rest = tail;
        }
        [b'+', tail @ ..] => rest = tail,
        [b'n', b'a', b'n', ..] | [b'n', b'u', b'l', b'l', ..] => return (f64::NAN, skipped + 3),
        [b'i', b'n', b'f', ..] => return (f64::INFINITY, skipped + 3),
        _ => {}
    }

    let mut at = text.len() - rest.len();
    let (mut number, length) = digits(&text[at..]);
    at += length;

    let (mut fraction, mut fraction_length) = (0.0, 0);
    if text.get(at) == Some(&b'.') {
        at += 1;
        (fraction, fraction_length) = digits(&text[at..]);
        at += fraction_length;
    }

    let mut scale = None;
    if let Some(b'e' | b'E') = text.get(at) {
        let (negative, skip) = match text.get(at + 1) {
            Some(b'-') => (true, 2),
            Some(b'+') => (false, 2),
            _ => (false, 1),
        };
        let (exponent, length) = digits(&text[at + skip..]);
        if length > 0 {
            at += skip + length;
            scale = Some(10f64.powf(if negative { -exponent } else { exponent }));
        }
    }

    if let Some(scale) = scale {
        number *= scale;
    }
    if fraction_length > 0 {
        number += fraction / 10f64.powf(fraction_length as f64) * scale.unwrap_or(1.0);
    }
    (sign * number, at)
}
