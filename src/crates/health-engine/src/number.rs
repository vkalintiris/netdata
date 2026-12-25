// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers as the C library of the Agent reads and prints them. The hash of an alert depends on each digit.

use crate::text::is_space;

/// Reads a number at the start of `text`, as `str2ndd()` does. Returns it with the number of bytes read, which is 0 (and
/// the number 0) if there is none.
pub(crate) fn read(text: &[u8]) -> (f64, usize) {
    let mut at = spaces(text);
    let mut sign = 1.0;

    match &text[at..] {
        [b'-', ..] => {
            sign = -1.0;
            at += 1;
        }
        [b'+', ..] => at += 1,
        [b'n', b'a', b'n', ..] | [b'n', b'u', b'l', b'l', ..] => return (f64::NAN, at + 3),
        [b'i', b'n', b'f', ..] => return (f64::INFINITY, at + 3),
        _ => {}
    }

    let (mut number, digits) = read_digits(&text[at..]);
    at += digits;

    let (mut fraction, mut fraction_digits) = (0.0, 0);
    if text.get(at) == Some(&b'.') {
        at += 1;
        (fraction, fraction_digits) = read_digits(&text[at..]);
        at += fraction_digits;
    }

    let mut scale = None;
    if let Some(b'e' | b'E') = text.get(at) {
        let (negative, skip) = match text.get(at + 1) {
            Some(b'-') => (true, 2),
            Some(b'+') => (false, 2),
            _ => (false, 1),
        };
        let (exponent, digits) = read_digits(&text[at + skip..]);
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

/// The digits after any spaces. The spaces are not counted, so what follows them is read from the wrong place, as in C.
fn read_digits(text: &[u8]) -> (f64, usize) {
    let text = &text[spaces(text)..];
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

fn spaces(text: &[u8]) -> usize {
    text.iter().take_while(|c| is_space(**c)).count()
}

/// Reads a number at the start of `text`, as `strtof()` does. 0 if there is none; also for the words for infinity and nan.
pub(crate) fn read_float(text: &[u8]) -> f32 {
    let (negative, digits) = match text {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, text),
    };
    let number = match digits {
        [b'0', b'x' | b'X', rest @ ..] => read_hexadecimal(rest),
        _ => read_decimal(digits),
    };
    if negative { -number } else { number }
}

fn read_decimal(text: &[u8]) -> f32 {
    let (mantissa, _) = split_mantissa(text, u8::is_ascii_digit);
    let exponent = exponent_length(&text[mantissa.len()..], b'e');
    let number = &text[..mantissa.len() + exponent];
    std::str::from_utf8(number)
        .ok()
        .and_then(|number| number.parse().ok())
        .unwrap_or(0.0)
}

fn read_hexadecimal(text: &[u8]) -> f32 {
    let (mantissa, fraction_digits) = split_mantissa(text, u8::is_ascii_hexdigit);
    let length = exponent_length(&text[mantissa.len()..], b'p');
    let exponent = &text[mantissa.len()..][..length];

    // 60 bits, the last one set if a bit is lost: enough to round once, at the end.
    let (mut bits, mut scale) = (0u64, -4 * fraction_digits as i64);
    for digit in mantissa.iter().filter_map(|c| (*c as char).to_digit(16)) {
        if bits >> 56 == 0 {
            bits = bits << 4 | u64::from(digit);
        } else {
            bits |= u64::from(digit != 0);
            scale += 4;
        }
    }
    let (high, low) = (bits >> 8, bits & 0xff);
    if high >> 40 != 0 {
        bits = high | u64::from(low != 0);
        scale += 8;
    }

    if let [_, exponent @ ..] = exponent {
        let exponent = std::str::from_utf8(exponent).unwrap_or_default();
        let limit = if exponent.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        } / 2;
        scale = scale.saturating_add(exponent.parse().unwrap_or(limit));
    }
    // In two steps, as the first alone may leave the range of a double.
    let scale = scale.clamp(-2000, 2000) as i32;
    (bits as f64 * 2f64.powi(scale / 2) * 2f64.powi(scale - scale / 2)) as f32
}

/// The digits with a point among them, if there is a digit, and how many follow the point.
fn split_mantissa(text: &[u8], is_digit: fn(&u8) -> bool) -> (&[u8], usize) {
    let whole = text.iter().take_while(|c| is_digit(c)).count();
    let fraction = match text.get(whole) {
        Some(b'.') => text[whole + 1..].iter().take_while(|c| is_digit(c)).count(),
        _ => return (&text[..whole], 0),
    };
    if whole + fraction == 0 {
        return (b"", 0);
    }
    (&text[..whole + 1 + fraction], fraction)
}

/// The length of an exponent at the start of the text, with its letter, or 0.
fn exponent_length(text: &[u8], letter: u8) -> usize {
    if !text
        .first()
        .is_some_and(|c| c.eq_ignore_ascii_case(&letter))
    {
        return 0;
    }
    let sign = usize::from(matches!(text.get(1), Some(b'-' | b'+')));
    match text[1 + sign..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count()
    {
        0 => 0,
        digits => 1 + sign + digits,
    }
}

/// Prints a finite number as `print_netdata_double()` does: up to 7 digits after the point, and an exponent for numbers
/// that do not fit in 64 bits.
pub(crate) fn print(out: &mut Vec<u8>, mut number: f64) {
    debug_assert!(number.is_finite());

    if number < 0.0 {
        out.push(b'-');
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

    out.extend_from_slice(integer.to_string().as_bytes());
    if fraction != 0 {
        let fraction = format!("{fraction:0digits$}");
        out.push(b'.');
        out.extend_from_slice(fraction.trim_end_matches('0').as_bytes());
    }
    if exponent != 0 {
        out.extend_from_slice(format!("e+{exponent}").as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_inside_a_number_are_skipped_but_not_counted() {
        assert_eq!(read(b"1. 5"), (1.5, 3));
        assert_eq!(read(b" \t-12.5e1x"), (-125.0, 9));
        assert_eq!(read(b"7e"), (7.0, 1));
        assert_eq!(read(b"x"), (0.0, 0));
    }

    #[test]
    fn floats_are_rounded_once() {
        assert_eq!(read_float(b"1.5x"), 1.5);
        assert_eq!(read_float(b".5e1e"), 5.0);
        assert_eq!(read_float(b"-2e"), -2.0);
        assert_eq!(read_float(b"."), 0.0);
        assert_eq!(read_float(b"infinity"), 0.0);
        assert_eq!(read_float(b"1e99999999999"), f32::INFINITY);
        // Halfway between two floats, and a little more: a double would lose the difference.
        assert_eq!(read_float(b"1.00000017881393432617187499"), 1.0000001);
        assert_eq!(read_float(b"1.00000017881393432617187501"), 1.0000002);
        assert_eq!(read_float(b"0x1.8p1"), 3.0);
        assert_eq!(read_float(b"0X.8"), 0.5);
        assert_eq!(read_float(b"0x"), 0.0);
        assert_eq!(read_float(b"0x1.000001p0"), 1.0);
        assert_eq!(read_float(b"0x1.00000100000000000000000001"), 1.0000001);
        assert_eq!(read_float(b"0x1p-149"), f32::from_bits(1));
        assert_eq!(read_float(b"0x1p-99999999999999999999"), 0.0);
    }

    #[test]
    fn large_numbers_have_an_exponent() {
        let text = |number| {
            let mut out = Vec::new();
            print(&mut out, number);
            String::from_utf8(out).unwrap()
        };
        assert_eq!(text(-0.12345678), "-0.1234568");
        assert_eq!(text(0.99999999), "1");
        assert_eq!(text(1e18), "1000000000000000000");
        assert_eq!(text(2e18), "2e+18");
    }
}
