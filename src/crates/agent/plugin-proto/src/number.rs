// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers as they travel: decimal, `0x` hex, `#` base64 integers, and `%` hex or `@` base64 IEEE 754 doubles.
//!
//! The base64 here is positional, most significant digit first; it is not the RFC 4648 byte encoding.
//! Decoding never fails: it reads what it can and ignores the rest, and overflow wraps, as in C.

const BASE64_DIGITS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
const INVALID: u8 = 255;

const fn reverse_of(digits: &[u8], fold_case: bool) -> [u8; 256] {
    let mut table = [INVALID; 256];
    let mut i = 0;
    while i < digits.len() {
        table[digits[i] as usize] = i as u8;
        if fold_case {
            table[digits[i].to_ascii_lowercase() as usize] = i as u8;
        }
        i += 1;
    }
    table
}

static BASE64_VALUES: [u8; 256] = reverse_of(BASE64_DIGITS, false);
static HEX_VALUES: [u8; 256] = reverse_of(HEX_DIGITS, true);

/// C's `isspace()`.
#[inline]
fn skip_space(s: &[u8]) -> &[u8] {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t'..=b'\r') {
        i += 1;
    }
    &s[i..]
}

#[inline]
fn byte(s: &[u8], i: usize) -> u8 {
    s.get(i).copied().unwrap_or(0)
}

/// The digits of a power-of-two base after optional white space, and the bytes consumed.
#[inline]
fn positional(s: &[u8], values: &[u8; 256], bits: u32) -> (u64, usize) {
    let digits = skip_space(s);
    let mut n = 0u64;
    let mut used = 0;
    while used < digits.len() {
        let value = values[usize::from(digits[used])];
        if value == INVALID {
            break;
        }
        n = (n << bits) | u64::from(value);
        used += 1;
    }
    (n, s.len() - digits.len() + used)
}

#[inline]
fn decimal_digits(s: &[u8]) -> u64 {
    let mut n = 0u64;
    for &c in s {
        if !c.is_ascii_digit() {
            break;
        }
        n = n.wrapping_mul(10).wrapping_add(u64::from(c - b'0'));
    }
    n
}

/// `str2uint64_t()`: unsigned decimal.
pub fn decimal_u64(s: &[u8]) -> u64 {
    decimal_digits(skip_space(s))
}

/// `str2ll()`: signed decimal.
pub fn decimal_i64(s: &[u8]) -> i64 {
    let s = skip_space(s);
    match s.first() {
        Some(b'-') => decimal_u64(&s[1..]).wrapping_neg() as i64,
        Some(b'+') => decimal_u64(&s[1..]) as i64,
        _ => decimal_digits(s) as i64,
    }
}

/// `str2u()`: unsigned decimal, wrapping at 32 bits.
pub fn decimal_u32(s: &[u8]) -> u32 {
    decimal_u64(s) as u32
}

/// `str2i()`: signed decimal, wrapping at 32 bits.
pub fn decimal_i32(s: &[u8]) -> i32 {
    decimal_i64(s) as i32
}

/// `strtoll()` base 10: signed decimal that saturates instead of wrapping.
pub(crate) fn saturating_i64(s: &[u8]) -> i64 {
    let s = skip_space(s);
    let (negative, digits) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    digits
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .fold(0i64, |n, &c| {
            let digit = i64::from(c - b'0');
            let n = n.saturating_mul(10);
            if negative {
                n.saturating_sub(digit)
            } else {
                n.saturating_add(digit)
            }
        })
}

/// `strtoull()`: an optional sign, `0x` when the base is 16, and `u64::MAX` on overflow.
pub(crate) fn strtoull(s: &[u8], base: u32) -> (u64, usize) {
    let mut t = skip_space(s);
    let negative = t.first() == Some(&b'-');
    if matches!(t.first(), Some(b'-' | b'+')) {
        t = &t[1..];
    }
    if base == 16
        && byte(t, 0) == b'0'
        && byte(t, 1) | 0x20 == b'x'
        && byte(t, 2).is_ascii_hexdigit()
    {
        t = &t[2..];
    }
    let mut n = 0u64;
    let mut used = 0;
    let mut overflow = false;
    while let Some(digit) = char::from(byte(t, used)).to_digit(base) {
        match n
            .checked_mul(u64::from(base))
            .and_then(|n| n.checked_add(u64::from(digit)))
        {
            Some(v) => n = v,
            None => overflow = true,
        }
        used += 1;
    }
    if used == 0 {
        return (0, 0);
    }
    let n = if overflow {
        u64::MAX
    } else if negative {
        n.wrapping_neg()
    } else {
        n
    };
    (n, s.len() - t.len() + used)
}

/// `str2ull_encoded()`: an unsigned integer in any of its encodings.
#[inline]
pub fn u64_encoded(s: &[u8]) -> u64 {
    match s {
        [b'#', rest @ ..] => positional(rest, &BASE64_VALUES, 6).0,
        [b'0', b'x', rest @ ..] => positional(rest, &HEX_VALUES, 4).0,
        _ => decimal_u64(s),
    }
}

/// `str2ll_encoded()`: an optional `-` and then an unsigned integer in any encoding.
#[inline]
pub fn i64_encoded(s: &[u8]) -> i64 {
    match s {
        [b'-', rest @ ..] => u64_encoded(rest).wrapping_neg() as i64,
        _ => u64_encoded(s) as i64,
    }
}

/// The digits of one part of a decimal number, as `str2ndd_parse_double_decimal_digits_internal()`: the value and
/// how many digits it has, not counting the white space it skips.
fn double_digits(s: &[u8]) -> (f64, usize) {
    let s = skip_space(s);
    let mut n = 0.0f64;
    let mut used = 0;
    while byte(s, used).is_ascii_digit() {
        let mut chunk = 0u64;
        let mut exponent = 0u32;
        while byte(s, used).is_ascii_digit() && chunk < u64::MAX / 10 {
            chunk = chunk * 10 + u64::from(s[used] - b'0');
            used += 1;
            exponent += 1;
        }
        n = n * 10f64.powf(f64::from(exponent)) + chunk as f64;
    }
    (n, used)
}

/// `str2ndd()`: decimal text, with `nan`, `null` and `inf`.
fn decimal_double(src: &[u8]) -> (f64, usize) {
    let s = skip_space(src);
    let start = src.len() - s.len();
    let mut i = 0;
    let mut sign = 1.0;
    match byte(s, 0) {
        b'-' => {
            sign = -1.0;
            i = 1;
        }
        b'+' => i = 1,
        b'n' if s.starts_with(b"nan") => return (f64::NAN, start + 3),
        // C consumes three of the four letters of "null"
        b'n' if s.starts_with(b"null") => return (f64::NAN, start + 3),
        b'i' if s.starts_with(b"inf") => return (f64::INFINITY, start + 3),
        _ => {}
    }

    // Digit counts exclude skipped white space while the cursor does not: kept, as it moves the end C reports.
    let tail = |i: usize| s.get(i..).unwrap_or(&[]);
    let (mut result, integral) = double_digits(tail(i));
    i += integral;

    let mut fractional = 0.0;
    let mut fractional_digits = 0;
    if byte(s, i) == b'.' {
        i += 1;
        (fractional, fractional_digits) = double_digits(tail(i));
        i += fractional_digits;
    }

    let mut exponent = 0.0f64;
    let mut exponent_digits = 0;
    if matches!(byte(s, i), b'e' | b'E') {
        let at_e = i;
        i += 1;
        let mut exponent_sign = 1.0;
        if byte(s, i) == b'-' {
            exponent_sign = -1.0;
            i += 1;
        } else if byte(s, i) == b'+' {
            i += 1;
        }
        (exponent, exponent_digits) = double_digits(tail(i));
        if exponent_digits == 0 {
            exponent = 0.0;
            i = at_e;
        } else {
            i += exponent_digits;
            exponent *= exponent_sign;
        }
    }

    if exponent_digits > 0 {
        result *= 10f64.powf(exponent);
    }
    if fractional_digits > 0 {
        let scale = if exponent_digits > 0 {
            10f64.powf(exponent)
        } else {
            1.0
        };
        result += fractional / 10f64.powf(fractional_digits as f64) * scale;
    }
    (sign * result, start + i)
}

/// `str2ndd_encoded()`: a double in any encoding, and how many bytes of the input it used.
#[inline]
pub fn f64_prefix(s: &[u8]) -> (f64, usize) {
    match s.first() {
        Some(b'@') => {
            let (bits, used) = positional(&s[1..], &BASE64_VALUES, 6);
            return (f64::from_bits(bits), 1 + used);
        }
        Some(b'%') => {
            let (bits, used) = positional(&s[1..], &HEX_VALUES, 4);
            return (f64::from_bits(bits), 1 + used);
        }
        _ => {}
    }
    let (sign, t) = match s {
        [b'-', rest @ ..] => (-1.0, rest),
        _ => (1.0, s),
    };
    let skipped = s.len() - t.len();
    let (value, used) = match t {
        [b'#', rest @ ..] => {
            let (n, used) = positional(rest, &BASE64_VALUES, 6);
            (n as f64, 1 + used)
        }
        [b'0', b'x', rest @ ..] => {
            let (n, used) = positional(rest, &HEX_VALUES, 4);
            (n as f64, 2 + used)
        }
        _ => decimal_double(t),
    };
    (value * sign, skipped + used)
}

/// A number as it arrived, decoded only when asked, so that it can be forwarded without being re-encoded.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Encoded<'a>(pub &'a [u8]);

impl<'a> Encoded<'a> {
    /// The bytes on the wire.
    pub fn raw(self) -> &'a [u8] {
        self.0
    }
    #[inline]
    pub fn as_u64(self) -> u64 {
        u64_encoded(self.0)
    }
    #[inline]
    pub fn as_i64(self) -> i64 {
        i64_encoded(self.0)
    }
    /// Seconds since the epoch: C casts the unsigned value to `time_t`.
    #[inline]
    pub fn as_time(self) -> i64 {
        u64_encoded(self.0) as i64
    }
    #[inline]
    pub fn as_f64(self) -> f64 {
        f64_prefix(self.0).0
    }
}

impl std::fmt::Debug for Encoded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Encoded({:?})", String::from_utf8_lossy(self.0))
    }
}

/// How numbers are written, chosen by what the receiving peer can parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Decimal,
    Hex,
    Base64,
}

/// Appends the digits of a power-of-two base, or of base 10, most significant first.
#[inline]
fn push_digits(out: &mut Vec<u8>, mut value: u64, base: u64, digits: &[u8]) {
    let mut buffer = [0u8; 24];
    let mut at = buffer.len();
    loop {
        at -= 1;
        buffer[at] = digits[(value % base) as usize];
        value /= base;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&buffer[at..]);
}

/// Appends an unsigned integer.
#[inline]
pub fn push_u64(out: &mut Vec<u8>, encoding: Encoding, value: u64) {
    match encoding {
        Encoding::Decimal => push_digits(out, value, 10, HEX_DIGITS),
        Encoding::Hex => {
            out.extend_from_slice(b"0x");
            push_digits(out, value, 16, HEX_DIGITS);
        }
        Encoding::Base64 => {
            out.push(b'#');
            push_digits(out, value, 64, BASE64_DIGITS);
        }
    }
}

/// Appends a signed integer: a `-` before the encoded magnitude.
#[inline]
pub fn push_i64(out: &mut Vec<u8>, encoding: Encoding, value: i64) {
    if value < 0 {
        out.push(b'-');
    }
    push_u64(out, encoding, value.unsigned_abs());
}

/// Appends a double. The decimal form is `print_netdata_double()`: at most 7 decimals, or 18 with an exponent for
/// huge values, and `null` for anything that is not finite. The other forms carry the bits.
pub fn push_f64(out: &mut Vec<u8>, encoding: Encoding, value: f64) {
    match encoding {
        Encoding::Hex => {
            out.push(b'%');
            push_digits(out, value.to_bits(), 16, HEX_DIGITS);
        }
        Encoding::Base64 => {
            out.push(b'@');
            push_digits(out, value.to_bits(), 64, BASE64_DIGITS);
        }
        Encoding::Decimal => push_decimal_f64(out, value),
    }
}

fn push_decimal_f64(out: &mut Vec<u8>, mut value: f64) {
    if !value.is_finite() {
        out.extend_from_slice(b"null");
        return;
    }
    if value < 0.0 {
        out.push(b'-');
        value = -value;
    }

    let mut precision = 10_000_000u64;
    let mut width = 7;
    let mut exponent = 0i32;
    if value >= (u64::MAX / 10) as f64 {
        exponent = value.log10().floor() as i32;
        value /= 10f64.powf(f64::from(exponent));
        precision = 1_000_000_000_000_000_000;
        width = 18;
    }

    let mut integral = value.trunc() as u64;
    // llrint() rounds ties to even
    let mut fractional = (value.fract() * precision as f64).round_ties_even() as u64;
    if fractional >= precision {
        integral += 1;
        fractional -= precision;
    }

    push_u64(out, Encoding::Decimal, integral);
    if fractional != 0 {
        out.push(b'.');
        let at = out.len();
        push_u64(out, Encoding::Decimal, fractional);
        let zeros = width - (out.len() - at);
        out.splice(at..at, std::iter::repeat_n(b'0', zeros));
        while out.last() == Some(&b'0') {
            out.pop();
        }
    }
    if exponent != 0 {
        out.extend_from_slice(b"e+");
        push_u64(out, Encoding::Decimal, exponent as u64);
    }
}
