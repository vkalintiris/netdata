// SPDX-License-Identifier: GPL-3.0-or-later
//! Numbers as the C library of the Agent reads and prints them. The hash of an alert depends on each digit.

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
    text.iter()
        .take_while(|c| matches!(c, b' ' | b'\t'..=b'\r'))
        .count()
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
