// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers to text and back, as the daemon prints and reads them.
//!
//! Besides decimal, the streaming protocol and the APIs use compact forms: `0x1F` (integer in hex), `#Bf`
//! (integer in base64), `%3FF8…` (bits of a double in hex) and `@D/4…` (bits of a double in base64). A `-` may
//! precede the integer forms.
//!
//! The parsers that return a pair give the value and the number of bytes consumed (the C `endptr`).

use crate::cstr::{at, is_space, skip_spaces, until_nul};
use nd_base::SnFlags;

pub const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
pub const BASE64_DIGITS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The value of a hex digit, in either case.
pub fn hex_value(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// The value of a base64 digit (no padding character).
pub fn base64_value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

// ----------------------------------------------------------------------------
// printing

/// How a number is written. See the module documentation.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum NumberEncoding {
    #[default]
    Decimal,
    Hex,
    Base64,
}

fn push_radix(out: &mut Vec<u8>, mut value: u64, radix: u64, min_digits: usize) {
    let mut buf = [b'0'; 64];
    let mut n = 0;
    loop {
        let d = (value % radix) as usize;
        buf[63 - n] = if radix == 64 {
            BASE64_DIGITS[d]
        } else {
            HEX_DIGITS[d]
        };
        n += 1;
        value /= radix;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[64 - n.max(min_digits)..]);
}

pub fn print_u64(out: &mut Vec<u8>, value: u64) {
    push_radix(out, value, 10, 1);
}

pub fn print_i64(out: &mut Vec<u8>, value: i64) {
    if value < 0 {
        out.push(b'-');
    }
    print_u64(out, value.unsigned_abs());
}

pub fn print_u64_hex(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(b"0x");
    push_radix(out, value, 16, 1);
}

/// Hex with all 16 digits.
pub fn print_u64_hex_full(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(b"0x");
    push_radix(out, value, 16, 16);
}

pub fn print_u64_base64(out: &mut Vec<u8>, value: u64) {
    out.push(b'#');
    push_radix(out, value, 64, 1);
}

pub fn print_u64_encoded(out: &mut Vec<u8>, encoding: NumberEncoding, value: u64) {
    match encoding {
        NumberEncoding::Decimal => print_u64(out, value),
        NumberEncoding::Hex => print_u64_hex(out, value),
        NumberEncoding::Base64 => print_u64_base64(out, value),
    }
}

pub fn print_i64_encoded(out: &mut Vec<u8>, encoding: NumberEncoding, value: i64) {
    if value < 0 {
        out.push(b'-');
    }
    print_u64_encoded(out, encoding, value.unsigned_abs());
}

/// The daemon's decimal form of a double: up to 7 decimals without trailing zeros, exponential notation only for
/// values that do not fit in 64 bits, and `null` for NaN and infinity.
pub fn print_f64(out: &mut Vec<u8>, value: f64) {
    if !value.is_finite() {
        out.extend_from_slice(b"null");
        return;
    }

    let mut value = value;
    if value < 0.0 {
        out.push(b'-');
        value = value.abs();
    }

    let mut precision: u64 = 10_000_000;
    let mut digits = 7;
    let mut exponent = 0i32;
    if value >= (u64::MAX / 10) as f64 {
        exponent = value.log10().floor() as i32;
        value /= 10f64.powf(f64::from(exponent));
        precision = 1_000_000_000_000_000_000;
        digits = 18;
    }

    let mut integral = value.trunc() as u64;
    let mut fractional = (value.fract() * precision as f64).round_ties_even() as u64;
    if fractional >= precision {
        integral += 1;
        fractional -= precision;
    }

    print_u64(out, integral);

    if fractional != 0 {
        out.push(b'.');
        push_radix(out, fractional, 10, digits);
        while out.last() == Some(&b'0') {
            out.pop();
        }
    }

    if exponent != 0 {
        out.extend_from_slice(b"e+");
        print_u64(out, u64::from(exponent as u32));
    }
}

/// `%0.7f`, or `null` for NaN and infinity.
pub fn print_f64_fixed(out: &mut Vec<u8>, value: f64) {
    if value.is_finite() {
        out.extend_from_slice(format!("{value:.7}").as_bytes());
    } else {
        out.extend_from_slice(b"null");
    }
}

pub fn print_f64_encoded(out: &mut Vec<u8>, encoding: NumberEncoding, value: f64) {
    match encoding {
        NumberEncoding::Decimal => print_f64(out, value),
        NumberEncoding::Hex => {
            out.push(b'%');
            push_radix(out, value.to_bits(), 16, 1);
        }
        NumberEncoding::Base64 => {
            out.push(b'@');
            push_radix(out, value.to_bits(), 64, 1);
        }
    }
}

/// The flags of a stored point as the exports write them: `E` for an empty slot, else `A` (not anomalous, when
/// asked for) and `R` (reset), or `''` when there is neither (`buffer_print_sn_flags()`).
pub fn print_sn_flags(out: &mut Vec<u8>, flags: SnFlags, send_anomaly_bit: bool) {
    // SN_EMPTY_SLOT
    if flags.0 == 1 << 26 {
        out.push(b'E');
        return;
    }
    let start = out.len();
    if send_anomaly_bit && flags.0 & SnFlags::NOT_ANOMALOUS.0 != 0 {
        out.push(b'A');
    }
    if flags.0 & SnFlags::RESET.0 != 0 {
        out.push(b'R');
    }
    if out.len() == start {
        out.extend_from_slice(b"''");
    }
}

// ----------------------------------------------------------------------------
// parsing

/// Decimal digits from `i`, wrapping on overflow.
fn digits_u64(s: &[u8], mut i: usize) -> (u64, usize) {
    let mut n: u64 = 0;
    while at(s, i).is_ascii_digit() {
        n = n.wrapping_mul(10).wrapping_add(u64::from(s[i] - b'0'));
        i += 1;
    }
    (n, i)
}

/// `str2uint64_t()`: leading spaces and decimal digits.
pub fn str2uint64(s: &[u8]) -> (u64, usize) {
    digits_u64(s, skip_spaces(s, 0))
}

/// `str2uint32_t()`.
pub fn str2uint32(s: &[u8]) -> (u32, usize) {
    let (n, used) = str2uint64(s);
    (n as u32, used)
}

/// `str2ll()`: an optional sign, then digits.
pub fn str2ll(s: &[u8]) -> (i64, usize) {
    let mut i = skip_spaces(s, 0);
    let negative = at(s, i) == b'-';
    if negative || at(s, i) == b'+' {
        i += 1;
    }
    let (n, used) = str2uint64(&s[i..]);
    let n = if negative { n.wrapping_neg() } else { n };
    (n as i64, i + used)
}

/// `str2u()`.
pub fn str2u(s: &[u8]) -> u32 {
    str2uint32(s).0
}

/// `str2i()`.
pub fn str2i(s: &[u8]) -> i32 {
    str2ll(s).0 as i32
}

/// `str2ul()`.
pub fn str2ul(s: &[u8]) -> u64 {
    str2uint64(s).0
}

/// `str2l()`.
pub fn str2l(s: &[u8]) -> i64 {
    str2ll(s).0
}

fn radix_prefix(s: &[u8], shift: u32, value: fn(u8) -> Option<u8>) -> (u64, usize) {
    let mut i = skip_spaces(s, 0);
    let mut n: u64 = 0;
    while let Some(d) = value(at(s, i)) {
        n = (n << shift) | u64::from(d);
        i += 1;
    }
    (n, i)
}

/// Hex digits without a prefix.
pub fn str2uint64_hex(s: &[u8]) -> (u64, usize) {
    radix_prefix(s, 4, hex_value)
}

/// Base64 digits without a prefix.
pub fn str2uint64_base64(s: &[u8]) -> (u64, usize) {
    radix_prefix(s, 6, base64_value)
}

/// An unsigned integer in any of the three forms.
pub fn str2ull_encoded(s: &[u8]) -> u64 {
    if at(s, 0) == b'#' {
        str2uint64_base64(&s[1..]).0
    } else if at(s, 0) == b'0' && at(s, 1) == b'x' {
        str2uint64_hex(&s[2..]).0
    } else {
        str2uint64(s).0
    }
}

/// A signed integer in any of the three forms. Out of range values wrap around.
pub fn str2ll_encoded(s: &[u8]) -> i64 {
    if at(s, 0) == b'-' {
        str2ull_encoded(&s[1..]).wrapping_neg() as i64
    } else {
        str2ull_encoded(s) as i64
    }
}

/// One run of digits of `str2ndd()`: the value and the count of digits after any leading spaces.
fn ndd_digits(s: &[u8], from: usize) -> (f64, usize) {
    let start = skip_spaces(s, from);
    let mut i = start;
    let mut n = 0.0f64;
    while at(s, i).is_ascii_digit() {
        let mut chunk: u64 = 0;
        let mut exponent = 0u32;
        while at(s, i).is_ascii_digit() && chunk < u64::MAX / 10 {
            chunk = chunk * 10 + u64::from(s[i] - b'0');
            i += 1;
            exponent += 1;
        }
        n = n * 10f64.powf(f64::from(exponent)) + chunk as f64;
    }
    (n, i - start)
}

/// `str2ndd()`, the daemon's fast decimal parser. It also reads `nan`, `null` (as NaN) and `inf`.
///
/// It is not `strtod()`: it rounds differently in the last bits, and spaces after a sign, a dot or an exponent are
/// skipped without being counted as consumed. Both are kept, because stored and streamed values depend on it.
pub fn str2ndd(src: &[u8]) -> (f64, usize) {
    let mut s = skip_spaces(src, 0);
    let mut sign = 1.0;

    match at(src, s) {
        b'-' => {
            s += 1;
            sign = -1.0;
        }
        b'+' => s += 1,
        b'n' => {
            let next = [at(src, s + 1), at(src, s + 2), at(src, s + 3)];
            if next[0] == b'a' && next[1] == b'n' || next == *b"ull" {
                return (f64::NAN, s + 3);
            }
        }
        b'i' if at(src, s + 1) == b'n' && at(src, s + 2) == b'f' => return (f64::INFINITY, s + 3),
        _ => {}
    }

    let (mut result, integral_digits) = ndd_digits(src, s);
    s += integral_digits;

    let mut fraction = (0.0, 0);
    if at(src, s) == b'.' {
        s += 1;
        fraction = ndd_digits(src, s);
        s += fraction.1;
    }

    let mut exponent = 0.0;
    let mut exponent_digits = 0;
    if matches!(at(src, s), b'e' | b'E') {
        let e_at = s;
        s += 1;
        let mut exponent_sign = 1.0;
        if at(src, s) == b'-' {
            exponent_sign = -1.0;
            s += 1;
        } else if at(src, s) == b'+' {
            s += 1;
        }
        (exponent, exponent_digits) = ndd_digits(src, s);
        if exponent_digits == 0 {
            exponent = 0.0;
            s = e_at;
        } else {
            s += exponent_digits;
            exponent *= exponent_sign;
        }
    }

    if exponent_digits != 0 {
        result *= 10f64.powf(exponent);
    }
    if fraction.1 != 0 {
        let scale = if exponent_digits != 0 {
            10f64.powf(exponent)
        } else {
            1.0
        };
        result += fraction.0 / 10f64.powf(fraction.1 as f64) * scale;
    }

    (sign * result, s)
}

/// A double in any of the forms: the bit patterns, an integer form, or decimal through [`str2ndd`].
pub fn str2ndd_encoded(src: &[u8]) -> (f64, usize) {
    match at(src, 0) {
        b'@' => {
            let (bits, used) = str2uint64_base64(&src[1..]);
            return (f64::from_bits(bits), used + 1);
        }
        b'%' => {
            let (bits, used) = str2uint64_hex(&src[1..]);
            return (f64::from_bits(bits), used + 1);
        }
        _ => {}
    }

    let (sign, skip) = if at(src, 0) == b'-' {
        (-1.0, 1)
    } else {
        (1.0, 0)
    };
    let rest = &src[skip..];

    let (value, used) = if at(rest, 0) == b'#' {
        let (n, used) = str2uint64_base64(&rest[1..]);
        (n as f64, used + 1)
    } else if at(rest, 0) == b'0' && at(rest, 1) == b'x' {
        let (n, used) = str2uint64_hex(&rest[2..]);
        (n as f64, used + 2)
    } else {
        str2ndd(rest)
    };

    (value * sign, skip + used)
}

// ----------------------------------------------------------------------------
// strtod()

fn starts_with_nocase(s: &[u8], word: &[u8]) -> bool {
    s.len() >= word.len() && s[..word.len()].eq_ignore_ascii_case(word)
}

/// `mantissa * 2^exponent` rounded to the nearest double, ties to even. `sticky` marks dropped non-zero bits.
fn assemble_binary(mantissa: u64, exponent: i64, sticky: bool) -> f64 {
    if mantissa == 0 {
        return 0.0;
    }
    let length = i64::from(64 - mantissa.leading_zeros());
    let top = exponent.saturating_add(length - 1);
    if top > 1023 {
        return f64::INFINITY;
    }
    if top < -1075 {
        return 0.0;
    }
    let precision = if top >= -1022 { 53 } else { 53 - (-1022 - top) };
    let drop = length - precision;
    let (mut kept, mut exponent) = (mantissa, exponent);
    if drop > 0 {
        let wide = u128::from(mantissa);
        let half = 1u128 << (drop - 1);
        let rest = wide & ((half << 1) - 1);
        kept = (wide >> drop) as u64;
        if rest > half || (rest == half && (sticky || kept & 1 == 1)) {
            kept += 1;
        }
        exponent += drop;
    }
    // two steps, so that neither power of two leaves the range of a double
    let first = exponent / 2;
    kept as f64 * 2f64.powi(first as i32) * 2f64.powi((exponent - first) as i32)
}

/// The exponent of a number, when `marker` is followed by digits.
fn exponent_suffix(s: &[u8], i: usize, marker: u8) -> (i64, usize) {
    if !at(s, i).eq_ignore_ascii_case(&marker) {
        return (0, i);
    }
    let mut j = i + 1;
    let negative = at(s, j) == b'-';
    if negative || at(s, j) == b'+' {
        j += 1;
    }
    if !at(s, j).is_ascii_digit() {
        return (0, i);
    }
    let mut n: i64 = 0;
    while at(s, j).is_ascii_digit() {
        n = (n * 10 + i64::from(s[j] - b'0')).min(1 << 40);
        j += 1;
    }
    (if negative { -n } else { n }, j)
}

fn hex_float(s: &[u8], start: usize) -> Option<(f64, usize)> {
    let mut i = start;
    let (mut mantissa, mut exponent, mut sticky) = (0u64, 0i64, false);
    let (mut digits, mut dot) = (0usize, false);
    loop {
        let c = at(s, i);
        if let Some(d) = hex_value(c) {
            digits += 1;
            if mantissa >> 60 == 0 {
                mantissa = mantissa << 4 | u64::from(d);
                if dot {
                    exponent -= 4;
                }
            } else {
                sticky |= d != 0;
                if !dot {
                    exponent += 4;
                }
            }
        } else if c == b'.' && !dot {
            dot = true;
        } else {
            break;
        }
        i += 1;
    }
    if digits == 0 {
        return None;
    }
    let (e, end) = exponent_suffix(s, i, b'p');
    Some((
        assemble_binary(mantissa, exponent.saturating_add(e), sticky),
        end,
    ))
}

/// C `strtod()` in the C locale: decimal and hex floats, `inf`, `infinity` and `nan(...)`, correctly rounded.
/// Nothing consumed means there is no number.
pub fn strtod(s: &[u8]) -> (f64, usize) {
    let s = until_nul(s);
    let mut i = 0;
    while is_space(at(s, i)) {
        i += 1;
    }
    let negative = at(s, i) == b'-';
    if negative || at(s, i) == b'+' {
        i += 1;
    }
    let signed = |v: f64| if negative { -v } else { v };
    let rest = &s[i..];

    if starts_with_nocase(rest, b"inf") {
        let n = if starts_with_nocase(rest, b"infinity") {
            8
        } else {
            3
        };
        return (signed(f64::INFINITY), i + n);
    }
    if starts_with_nocase(rest, b"nan") {
        let mut end = i + 3;
        if at(s, end) == b'(' {
            let mut j = end + 1;
            while at(s, j).is_ascii_alphanumeric() || at(s, j) == b'_' {
                j += 1;
            }
            if at(s, j) == b')' {
                end = j + 1;
            }
        }
        return (signed(f64::NAN), end);
    }
    if at(s, i) == b'0'
        && at(s, i + 1).eq_ignore_ascii_case(&b'x')
        && let Some((v, end)) = hex_float(s, i + 2)
    {
        return (signed(v), end);
    }

    let mut end = i;
    let mut digits = 0;
    while at(s, end).is_ascii_digit() {
        end += 1;
        digits += 1;
    }
    if at(s, end) == b'.' {
        end += 1;
        while at(s, end).is_ascii_digit() {
            end += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return (0.0, 0);
    }
    end = exponent_suffix(s, end, b'e').1;

    // the slice is ASCII and a valid Rust float literal
    let value = std::str::from_utf8(&s[i..end])
        .ok()
        .and_then(|t| t.parse::<f64>().ok());
    (signed(value.unwrap_or(0.0)), end)
}

#[cfg(test)]
mod tests;
