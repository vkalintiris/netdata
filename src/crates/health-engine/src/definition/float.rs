// SPDX-License-Identifier: GPL-3.0-or-later
//! The one number of a rule that C reads as a `float`.

/// Reads a number at the start of `text`, as `strtof()` does. 0 if there is none; also for the words for infinity and nan.
pub(super) fn read(text: &[u8]) -> f32 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_are_rounded_once() {
        assert_eq!(read(b"1.5x"), 1.5);
        assert_eq!(read(b".5e1e"), 5.0);
        assert_eq!(read(b"-2e"), -2.0);
        assert_eq!(read(b"."), 0.0);
        assert_eq!(read(b"infinity"), 0.0);
        assert_eq!(read(b"1e99999999999"), f32::INFINITY);
        // Halfway between two floats, and a little more: a double would lose the difference.
        assert_eq!(read(b"1.00000017881393432617187499"), 1.0000001);
        assert_eq!(read(b"1.00000017881393432617187501"), 1.0000002);
        assert_eq!(read(b"0x1.8p1"), 3.0);
        assert_eq!(read(b"0X.8"), 0.5);
        assert_eq!(read(b"0x"), 0.0);
        assert_eq!(read(b"0x1.000001p0"), 1.0);
        assert_eq!(read(b"0x1.00000100000000000000000001"), 1.0000001);
        assert_eq!(read(b"0x1p-149"), f32::from_bits(1));
        assert_eq!(read(b"0x1p-99999999999999999999"), 0.0);
    }
}
