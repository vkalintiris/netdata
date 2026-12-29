// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected values were produced by `size_parse()`, `entries_parse()` and their printers in the C build.

use super::*;

#[test]
fn parsing() {
    let value = |s, unit| parse(s, unit).map(|p| p.value);
    assert_eq!(
        parse("50GiBs", "B"),
        Some(Parsed {
            value: 53_687_091_200,
            unit_truncated: true
        })
    );
    assert_eq!(value("1.5k", "B"), Some(1500));
    assert_eq!(value("10 KiBytes", "KiB"), Some(10));
    assert_eq!(value("off", "B"), Some(0));
    assert_eq!(value("-1", "B"), None);
    assert_eq!(value("1025", "KiB"), Some(1025));
    assert_eq!(value("512B", "KiB"), Some(1));
    assert_eq!(value("2.5M", "B"), Some(2_500_000));
    assert_eq!(value("1", "kb"), None);
    assert_eq!(parse_entries("2.5M", "K"), Some(2500));
    assert_eq!(parse_entries("50GiBs", ""), None);
}

#[test]
fn printing() {
    let cases: &[(u64, &str, bool, &str)] = &[
        (1536, "B", true, "1.5KiB"),
        (1537, "B", true, "1537B"),
        (1537, "B", false, "1.5KiB"),
        (1024, "MiB", true, "1024MiB"),
        (1_000_000, "B", true, "1000000B"),
        (0, "B", true, "off"),
        (u64::MAX, "B", true, "18446744073709551616.00B"),
        (1, "k", true, "1k"),
    ];
    for &(value, unit, accurate, expected) in cases {
        assert_eq!(format(value, unit, accurate).as_deref(), Some(expected));
    }
    assert_eq!(format(1, "x", true), None);
    assert_eq!(
        format_entries(1_000_000, "", true).as_deref(),
        Some("1000K")
    );
    assert_eq!(format_entries(1537, "", false).as_deref(), Some("1.54K"));
}
