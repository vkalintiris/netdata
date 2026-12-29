// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers as the protocol prints and reads them (`buffer.h` and `inlined.h`). Readers never fail: they stop at the
//! first byte that does not fit, and overflow wraps.

use std::fmt::Write as _;

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `buffer_print_uint64_base64()`: positional base 64, not RFC 4648.
fn push_base64(out: &mut String, value: u64) {
    let digits = (64 - value.leading_zeros()).div_ceil(6).max(1);
    for i in (0..digits).rev() {
        out.push(BASE64[(value >> (i * 6) & 63) as usize] as char);
    }
}

/// How integers and doubles are written on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    Decimal,
    Base64,
}

pub(crate) fn push_u64(out: &mut String, encoding: Encoding, value: u64) {
    match encoding {
        Encoding::Decimal => {
            let _ = write!(out, "{value}");
        }
        Encoding::Base64 => {
            out.push('#');
            push_base64(out, value);
        }
    }
}

pub(crate) fn push_i64(out: &mut String, encoding: Encoding, value: i64) {
    if value < 0 {
        out.push('-');
    }
    push_u64(out, encoding, value.unsigned_abs());
}

pub(crate) fn push_f64(out: &mut String, encoding: Encoding, value: f64) {
    match encoding {
        Encoding::Decimal if !value.is_finite() => out.push_str("null"),
        Encoding::Decimal => print_netdata_double(out, value),
        Encoding::Base64 => {
            out.push('@');
            push_base64(out, value.to_bits());
        }
    }
}

/// `print_netdata_double()` of a finite number.
pub(crate) fn print_netdata_double(out: &mut String, mut number: f64) {
    if number < 0.0 {
        out.push('-');
        number = -number;
    }

    let (mut precision, mut digits) = (10_000_000u64, 7);
    let mut exponent = 0;
    if number >= (u64::MAX / 10) as f64 {
        exponent = number.log10().floor() as i32;
        number /= 10f64.powf(f64::from(exponent));
        (precision, digits) = (1_000_000_000_000_000_000, 18);
    }

    let mut integer = number.trunc() as u64;
    let mut fraction = (number.fract() * precision as f64).round_ties_even() as u64;
    if fraction >= precision {
        integer += 1;
        fraction -= precision;
    }

    let _ = write!(out, "{integer}");
    if fraction != 0 {
        let fraction = format!("{fraction:0digits$}");
        out.push('.');
        out.push_str(fraction.trim_end_matches('0'));
    }
    if exponent != 0 {
        let _ = write!(out, "e+{exponent}");
    }
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn skip_spaces(text: &[u8]) -> &[u8] {
    &text[text.iter().take_while(|c| is_space(**c)).count()..]
}

fn fold_digits(text: &[u8], radix: u32, digit: impl Fn(u8) -> Option<u32>) -> u64 {
    text.iter().map_while(|c| digit(*c)).fold(0u64, |n, d| {
        n.wrapping_mul(u64::from(radix)).wrapping_add(u64::from(d))
    })
}

/// `str2uint64_t()`.
pub(crate) fn str2u64(text: &str) -> u64 {
    fold_digits(skip_spaces(text.as_bytes()), 10, |c| {
        (c as char).to_digit(10)
    })
}

fn str2u64_hex(text: &[u8]) -> u64 {
    fold_digits(skip_spaces(text), 16, |c| (c as char).to_digit(16))
}

fn str2u64_base64(text: &[u8]) -> u64 {
    fold_digits(skip_spaces(text), 64, |c| {
        BASE64.iter().position(|d| *d == c).map(|p| p as u32)
    })
}

/// `str2i()`: an optional sign and digits.
pub(crate) fn str2i(text: &str) -> i32 {
    let text = skip_spaces(text.as_bytes());
    let digits = |t: &[u8]| fold_digits(t, 10, |c| (c as char).to_digit(10)) as u32;
    match text {
        [b'-', rest @ ..] => digits(rest).wrapping_neg() as i32,
        [b'+', rest @ ..] => digits(rest) as i32,
        _ => digits(text) as i32,
    }
}

/// `str2ull_encoded()`.
pub(crate) fn str2ull_encoded(text: &str) -> u64 {
    match text.as_bytes() {
        [b'#', rest @ ..] => str2u64_base64(rest),
        [b'0', b'x', rest @ ..] => str2u64_hex(rest),
        _ => str2u64(text),
    }
}

/// `str2ll_encoded()`.
pub(crate) fn str2ll_encoded(text: &str) -> i64 {
    match text.strip_prefix('-') {
        Some(rest) => str2ull_encoded(rest).wrapping_neg() as i64,
        None => str2ull_encoded(text) as i64,
    }
}

/// `str2ndd_encoded()`.
pub(crate) fn str2ndd_encoded(text: &str) -> f64 {
    match text.as_bytes() {
        [b'@', rest @ ..] => f64::from_bits(str2u64_base64(rest)),
        [b'%', rest @ ..] => f64::from_bits(str2u64_hex(rest)),
        bytes => {
            let (sign, bytes) = match bytes {
                [b'-', rest @ ..] => (-1.0, rest),
                _ => (1.0, bytes),
            };
            let value = match bytes {
                [b'#', rest @ ..] => str2u64_base64(rest) as f64,
                [b'0', b'x', rest @ ..] => str2u64_hex(rest) as f64,
                _ => str2ndd(bytes).0,
            };
            value * sign
        }
    }
}

/// The digits after any spaces. The spaces are not counted, so what follows them is read from the wrong place, as in C.
fn read_digits(text: &[u8]) -> (f64, usize) {
    let text = skip_spaces(text);
    let mut at = 0;
    let mut number = 0.0;

    while text.get(at).is_some_and(u8::is_ascii_digit) {
        let start = at;
        let mut part = 0u64;
        while let Some(digit @ b'0'..=b'9') = text.get(at)
            && part < u64::MAX / 10
        {
            part = part * 10 + u64::from(digit - b'0');
            at += 1;
        }
        number = number * 10f64.powf((at - start) as f64) + part as f64;
    }
    (number, at)
}

/// `str2ndd()`: the number at the start of `text` and the bytes it took, 0 if there is none.
pub(crate) fn str2ndd(text: &[u8]) -> (f64, usize) {
    let mut at = text.len() - skip_spaces(text).len();
    let mut sign = 1.0;

    match &text[at..] {
        [b'-', ..] => {
            sign = -1.0;
            at += 1;
        }
        [b'+', ..] => at += 1,
        [b'n', b'a', b'n', ..] => return (f64::NAN, at + 3),
        [b'n', b'u', b'l', b'l', ..] => return (f64::NAN, at + 3),
        [b'i', b'n', b'f', ..] => return (f64::INFINITY, at + 3),
        _ => {}
    }

    let (mut number, digits) = read_digits(&text[at..]);
    at += digits;

    let (mut fraction, mut fraction_digits) = (0.0, 0);
    if text.get(at) == Some(&b'.') {
        at += 1;
        (fraction, fraction_digits) = read_digits(&text[at.min(text.len())..]);
        at += fraction_digits;
    }

    let mut scale = None;
    if let Some(b'e' | b'E') = text.get(at) {
        let (negative, skip) = match text.get(at + 1) {
            Some(b'-') => (true, 2),
            Some(b'+') => (false, 2),
            _ => (false, 1),
        };
        let (exponent, digits) = read_digits(&text[(at + skip).min(text.len())..]);
        if digits > 0 {
            at += skip + digits;
            scale = Some(10f64.powf(if negative { -exponent } else { exponent }));
        }
    }

    if let Some(scale) = scale {
        number *= scale;
    }
    if fraction_digits > 0 {
        number += fraction / 10f64.powf(fraction_digits as f64) * scale.unwrap_or(1.0);
    }
    (sign * number, at)
}

/// `strtoll()` or `strtoull()` of glibc without the saturation: magnitude, sign, overflow and bytes used.
pub(crate) struct Integer {
    pub magnitude: u64,
    pub negative: bool,
    pub overflow: bool,
    pub used: usize,
}

/// `base` is 0 to accept the `0x` and octal prefixes, else 10.
pub(crate) fn scan_integer(text: &str, base: u32) -> Integer {
    let bytes = text.as_bytes();
    let mut at = bytes.len() - skip_spaces(bytes).len();
    let negative = bytes.get(at) == Some(&b'-');
    if matches!(bytes.get(at), Some(b'-' | b'+')) {
        at += 1;
    }

    let mut radix = 10;
    if base == 0 && bytes.get(at) == Some(&b'0') {
        radix = 8;
        if matches!(bytes.get(at + 1), Some(b'x' | b'X'))
            && bytes.get(at + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            radix = 16;
            at += 2;
        }
    }

    let start = at;
    let (mut magnitude, mut overflow) = (0u64, false);
    while let Some(d) = bytes.get(at).and_then(|c| (*c as char).to_digit(radix)) {
        match magnitude
            .checked_mul(u64::from(radix))
            .and_then(|m| m.checked_add(u64::from(d)))
        {
            Some(m) => magnitude = m,
            None => overflow = true,
        }
        at += 1;
    }

    Integer {
        magnitude,
        negative,
        overflow,
        used: if at == start { 0 } else { at },
    }
}

/// `strtol()` with base 0 on a 64-bit `long`: saturates.
pub(crate) fn strtol(text: &str) -> i64 {
    let n = scan_integer(text, 0);
    match (n.negative, n.overflow) {
        (false, false) if n.magnitude <= i64::MAX as u64 => n.magnitude as i64,
        (false, _) => i64::MAX,
        (true, false) if n.magnitude <= i64::MIN.unsigned_abs() => {
            n.magnitude.wrapping_neg() as i64
        }
        (true, _) => i64::MIN,
    }
}

/// `strtoul()` with base 0 on a 64-bit `long`.
pub(crate) fn strtoul(text: &str) -> u64 {
    let n = scan_integer(text, 0);
    match (n.overflow, n.negative) {
        (true, _) => u64::MAX,
        (false, true) => n.magnitude.wrapping_neg(),
        (false, false) => n.magnitude,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(encoding: Encoding, value: f64) -> String {
        let mut out = String::new();
        push_f64(&mut out, encoding, value);
        out
    }

    // Expected values: print_netdata_double() and the base64 alphabet of buffer.h.
    #[test]
    fn encodings() {
        assert_eq!(text(Encoding::Decimal, -0.12345678), "-0.1234568");
        assert_eq!(text(Encoding::Decimal, 2e18), "2e+18");
        assert_eq!(text(Encoding::Decimal, f64::NAN), "null");
        assert_eq!(text(Encoding::Base64, 0.0), "@A");
        let mut out = String::new();
        push_u64(&mut out, Encoding::Base64, 64);
        push_i64(&mut out, Encoding::Base64, -1);
        assert_eq!(out, "#BA-#B");
    }

    #[test]
    fn decoding() {
        assert_eq!(str2ull_encoded("#BA"), 64);
        assert_eq!(str2ull_encoded("0x1F"), 31);
        assert_eq!(str2ll_encoded("-#B"), -1);
        assert_eq!(str2ndd_encoded("%3FF8000000000000"), 1.5);
        assert_eq!(str2ndd_encoded("-inf"), f64::NEG_INFINITY);
        assert_eq!(strtol("0x10"), 16);
        assert_eq!(strtol("010"), 8);
        assert_eq!(strtoul("-1"), u64::MAX);
    }
}
