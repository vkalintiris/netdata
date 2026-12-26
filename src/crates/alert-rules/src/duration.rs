// SPDX-License-Identifier: GPL-3.0-or-later
//! Durations as in the files of Prometheus: `1h30m`, `500ms`, `0`.

const UNITS: [(&str, u64); 7] = [
    ("y", 365 * 24 * 3600 * 1000),
    ("w", 7 * 24 * 3600 * 1000),
    ("d", 24 * 3600 * 1000),
    ("h", 3600 * 1000),
    ("m", 60 * 1000),
    ("s", 1000),
    ("ms", 1),
];

/// Go counts nanoseconds in 63 bits.
const LONGEST_MS: u64 = i64::MAX as u64 / 1_000_000;

/// In milliseconds. The units go from the longest to the shortest, each at most once.
pub fn parse(text: &str) -> Result<i64, String> {
    if text == "0" {
        return Ok(0);
    }
    if text.is_empty() {
        return Err("a duration is missing".into());
    }
    let wrong = || format!("\"{text}\" is not a duration such as 5m or 1h30m");
    let (mut rest, mut units, mut total) = (text, &UNITS[..], 0u64);
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let count: u64 = rest[..digits].parse().map_err(|_| wrong())?;
        rest = &rest[digits..];
        let letters = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let unit = units.iter().position(|unit| unit.0 == &rest[..letters]);
        let unit = unit.ok_or_else(wrong)?;
        let long = || format!("\"{text}\" is longer than 292 years");
        let part = count.checked_mul(units[unit].1).ok_or_else(long)?;
        total = total.checked_add(part).ok_or_else(long)?;
        if total > LONGEST_MS {
            return Err(long());
        }
        rest = &rest[letters..];
        units = &units[unit + 1..];
    }
    Ok(total as i64)
}

/// The shortest text that [`parse`] reads as this.
pub fn text(milliseconds: i64) -> String {
    let mut left = milliseconds.unsigned_abs();
    if left == 0 {
        return "0s".into();
    }
    let mut text = String::new();
    for (unit, length) in UNITS {
        // As in Prometheus, 14 days are 2 weeks, and 10 days are not one week and 3 days.
        let whole = matches!(unit, "y" | "w" | "d");
        if left >= length && (!whole || left.is_multiple_of(length)) {
            text += &format!("{}{unit}", left / length);
            left %= length;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{parse, text};

    #[test]
    fn a_text_for_each_duration() {
        for (milliseconds, expected) in [
            (0, "0s"),
            (60_000, "1m"),
            (90_500, "1m30s500ms"),
            (14 * 86_400_000, "2w"),
            (10 * 86_400_000, "10d"),
            (86_400_000 + 1, "24h1ms"),
        ] {
            assert_eq!(text(milliseconds), expected);
            assert_eq!(parse(expected), Ok(milliseconds));
        }
    }

    #[test]
    fn units_from_the_longest_to_the_shortest() {
        assert_eq!(parse("1h30m"), Ok(5_400_000));
        assert_eq!(parse("1y2w3d4h5m6s7ms"), Ok(33_019_506_007));
        assert_eq!(parse("0"), Ok(0));
        assert_eq!(parse("0s"), Ok(0));
        for wrong in [
            "",
            "5",
            "m",
            "30m1h",
            "1m1m",
            "1.5h",
            "-5m",
            "5 m",
            "5M",
            "300y",
            "99999999999999999999s",
        ] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }
}
