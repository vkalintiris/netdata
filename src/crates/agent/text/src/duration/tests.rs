// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

/// The tables of `parsers/duration-unittest.c`: input, default unit, output unit, value, and how it prints.
/// Input, default unit, output unit, value, and the printed value.
type Case = (
    &'static str,
    &'static str,
    &'static str,
    Option<i64>,
    Option<&'static str>,
);

#[test]
fn c_parse_table() {
    let cases: &[Case] = &[
        ("5m", "s", "s", Some(300), Some("5m")),
        ("2h", "s", "s", Some(7200), Some("2h")),
        ("7d", "s", "s", Some(604800), Some("7d")),
        ("1w", "s", "d", Some(7), Some("7d")),
        ("30s", "s", "s", Some(30), Some("30s")),
        ("7 days", "s", "s", Some(604800), Some("7d")),
        ("2 hours", "s", "s", Some(7200), Some("2h")),
        ("30 seconds", "s", "s", Some(30), Some("30s")),
        ("5 minutes", "s", "s", Some(300), Some("5m")),
        ("1 week", "s", "d", Some(7), Some("7d")),
        ("2 months", "s", "d", Some(60), Some("2mo")),
        ("1 year", "s", "d", Some(365), Some("1y")),
        ("7 DAYS", "s", "s", Some(604800), Some("7d")),
        ("2 Hours", "s", "s", Some(7200), Some("2h")),
        ("30 SECONDS", "s", "s", Some(30), Some("30s")),
        ("5 Minutes", "s", "s", Some(300), Some("5m")),
        ("7days", "s", "s", Some(604800), Some("7d")),
        ("2hours", "s", "s", Some(7200), Some("2h")),
        ("30seconds", "s", "s", Some(30), Some("30s")),
        ("5minutes", "s", "s", Some(300), Some("5m")),
        ("1 day", "s", "s", Some(86400), Some("1d")),
        ("1 hour", "s", "s", Some(3600), Some("1h")),
        ("1 second", "s", "s", Some(1), Some("1s")),
        ("1 minute", "s", "s", Some(60), Some("1m")),
        ("1 week", "s", "d", Some(7), Some("7d")),
        ("1 month", "s", "d", Some(30), Some("1mo")),
        ("1 year", "s", "d", Some(365), Some("1y")),
        ("2 hours 30 minutes", "s", "s", Some(9000), Some("2h30m")),
        ("1 day 12 hours", "s", "s", Some(129600), Some("1d12h")),
        ("1 week 2 days", "s", "d", Some(9), Some("9d")),
        (
            "1 year 2 months 3 days",
            "s",
            "d",
            Some(428),
            Some("1y2mo3d"),
        ),
        ("2h 30 minutes", "s", "s", Some(9000), Some("2h30m")),
        ("1d 12 hours", "s", "s", Some(129600), Some("1d12h")),
        ("1 week 2d", "s", "d", Some(9), Some("9d")),
        ("100 milliseconds", "s", "ms", Some(100), Some("100ms")),
        ("50 microseconds", "s", "us", Some(50), Some("50us")),
        ("25 nanoseconds", "s", "ns", Some(25), Some("25ns")),
        ("100 MILLISECONDS", "s", "ms", Some(100), Some("100ms")),
        ("50 Microseconds", "s", "us", Some(50), Some("50us")),
        ("1.5 days", "s", "h", Some(36), Some("1d12h")),
        ("2.5 hours", "s", "m", Some(150), Some("2h30m")),
        ("0.5 minutes", "s", "s", Some(30), Some("30s")),
        ("30 sec", "s", "s", Some(30), Some("30s")),
        ("30 secs", "s", "s", Some(30), Some("30s")),
        ("2 hr", "s", "m", Some(120), Some("2h")),
        ("2 hrs", "s", "m", Some(120), Some("2h")),
        ("never", "s", "s", Some(0), Some("off")),
        ("NEVER", "s", "s", Some(0), Some("off")),
        ("Never", "s", "s", Some(0), Some("off")),
        ("off", "s", "s", Some(0), Some("off")),
        ("OFF", "s", "s", Some(0), Some("off")),
        ("Off", "s", "s", Some(0), Some("off")),
        ("-5 minutes", "s", "s", Some(-300), Some("-5m")),
        ("-2 hours", "s", "s", Some(-7200), Some("-2h")),
        ("-1 day", "s", "s", Some(-86400), Some("-1d")),
        ("7 days ago", "s", "s", Some(-604800), Some("-7d")),
        ("7d ago", "s", "s", Some(-604800), Some("-7d")),
        ("2 hours ago", "s", "s", Some(-7200), Some("-2h")),
        ("2h ago", "s", "s", Some(-7200), Some("-2h")),
        ("30 minutes ago", "s", "s", Some(-1800), Some("-30m")),
        ("30m ago", "s", "s", Some(-1800), Some("-30m")),
        ("1 year ago", "s", "d", Some(-365), Some("-1y")),
        ("1y ago", "s", "d", Some(-365), Some("-1y")),
        (
            "2 hours 30 minutes ago",
            "s",
            "s",
            Some(-9000),
            Some("-2h30m"),
        ),
        ("2h30m ago", "s", "s", Some(-9000), Some("-2h30m")),
        (
            "1 day 12 hours ago",
            "s",
            "s",
            Some(-129600),
            Some("-1d12h"),
        ),
        ("1d12h ago", "s", "s", Some(-129600), Some("-1d12h")),
        ("7 days AGO", "s", "s", Some(-604800), Some("-7d")),
        ("7 days Ago", "s", "s", Some(-604800), Some("-7d")),
        ("7daysago", "s", "s", Some(-604800), Some("-7d")),
        ("-7 days ago", "s", "s", Some(-604800), Some("-7d")),
        ("-2h ago", "s", "s", Some(-7200), Some("-2h")),
        ("invalid", "s", "s", None, None),
        ("5 invalidunit", "s", "s", None, None),
        ("abc days", "s", "s", None, None),
        ("", "s", "s", None, None),
        ("7 days ago extra", "s", "s", None, None),
        ("7 days agooo", "s", "s", None, None),
        ("ago", "s", "s", None, None),
        ("7 ago days", "s", "s", None, None),
        ("7 days ago 1 hour", "s", "s", None, None),
        ("7d ago 1h", "s", "s", None, None),
        ("-7d+1h", "s", "s", Some(-608400), Some("-7d1h")),
        ("1d-12h", "s", "s", Some(43200), Some("12h")),
        ("2h-3h", "s", "s", Some(-3600), Some("-1h")),
        ("3661s", "s", "s", Some(3661), Some("1h1m1s")),
        ("90000s", "s", "s", Some(90000), Some("1d1h")),
        ("31536000s", "s", "s", Some(31536000), Some("1y")),
        ("366d", "s", "d", Some(366), Some("1y1d")),
        ("100000000ns", "s", "ns", Some(100000000), Some("100ms")),
        ("3600000ms", "s", "ms", Some(3600000), Some("1h")),
        ("0.001s", "s", "ms", Some(1), Some("1ms")),
        ("1440m", "s", "h", Some(24), Some("1d")),
        ("10080m", "s", "d", Some(7), Some("7d")),
        ("0s", "s", "s", Some(0), Some("off")),
        ("0d", "s", "d", Some(0), Some("off")),
        ("60", "s", "s", Some(60), Some("1m")),
        ("3600", "s", "s", Some(3600), Some("1h")),
        ("86400", "s", "s", Some(86400), Some("1d")),
        ("7", "d", "d", Some(7), Some("7d")),
        ("24", "h", "h", Some(24), Some("1d")),
        ("60", "m", "m", Some(60), Some("1h")),
        ("1000", "ms", "ms", Some(1000), Some("1s")),
        ("1000000", "us", "us", Some(1000000), Some("1s")),
        ("1000000000", "ns", "ns", Some(1000000000), Some("1s")),
        ("-60", "s", "s", Some(-60), Some("-1m")),
        ("-3600", "s", "s", Some(-3600), Some("-1h")),
        ("-86400", "s", "s", Some(-86400), Some("-1d")),
        ("-7", "d", "d", Some(-7), Some("-7d")),
        ("-24", "h", "h", Some(-24), Some("-1d")),
        ("-60", "m", "m", Some(-60), Some("-1h")),
        ("1.5", "d", "d", Some(2), Some("2d")),
        ("2.5", "h", "h", Some(3), Some("3h")),
        ("0.5", "m", "m", Some(1), Some("1m")),
        ("1.5", "s", "s", Some(2), Some("2s")),
        ("-1.5", "h", "h", Some(-2), Some("-2h")),
        ("0", "s", "s", Some(0), Some("off")),
        ("-0", "s", "s", Some(0), Some("off")),
        ("+60", "s", "s", Some(60), Some("1m")),
        (" 60 ", "s", "s", Some(60), Some("1m")),
        ("1705318200", "s", "s", Some(1705318200), None),
        ("1609459200", "s", "s", Some(1609459200), None),
        ("946684800", "s", "s", Some(946684800), None),
        ("0", "s", "s", Some(0), Some("off")),
        ("-86400", "s", "s", Some(-86400), Some("-1d")),
        ("2147483647", "s", "s", Some(2147483647), None),
        ("4102444800", "s", "s", Some(4102444800), None),
        ("1705318200s", "s", "s", Some(1705318200), None),
        ("1705318200 seconds", "s", "s", Some(1705318200), None),
    ];
    for &(input, default_unit, output_unit, expected, reformatted) in cases {
        let got = parse(input, default_unit, output_unit);
        assert_eq!(got, expected, "{input:?}");
        if let (Some(value), Some(text)) = (got, reformatted) {
            assert_eq!(
                format(value, output_unit, false).as_deref(),
                Some(text),
                "{input:?}"
            );
        }
    }
}

#[test]
fn c_format_table() {
    let cases: &[(i64, &str, &str)] = &[
        (300, "s", "5m"),
        (7200, "s", "2h"),
        (86400, "s", "1d"),
        (604800, "s", "7d"),
        (2592000, "s", "1mo"),
        (31536000, "s", "1y"),
        (9000, "s", "2h30m"),
        (129600, "s", "1d12h"),
        (i64::MAX, "y", "9223372036854775807y"),
        (2372, "q", "584y4q"),
        (0, "s", "off"),
        (-300, "s", "-5m"),
        (i64::MIN, "y", "-9223372036854775808y"),
        (i64::MIN, "ns", "-292y5mo21d23h47m16s854ms775us808ns"),
    ];
    for &(value, unit, expected) in cases {
        assert_eq!(
            format(value, unit, false).as_deref(),
            Some(expected),
            "{value} {unit}"
        );
    }
}

// Printed by duration_snprintf() and duration_parse() of the C build.
#[test]
fn edge_cases() {
    assert_eq!(format(90061, "s", true).as_deref(), Some("1d 1h 1m 1s"));
    assert_eq!(format(10, "w", true).as_deref(), Some("2mo 1w"));
    assert_eq!(format(1, "fortnight", false), None);
    assert_eq!(parse("1M", "s", "s"), Some(60));
    assert_eq!(parse("1y 3q", "d", "d"), Some(635));
    assert_eq!(parse("1ago 2", "s", "s"), None);
    assert_eq!(parse_seconds("1y 3q"), Some(54_864_000));
    assert_eq!(round_to_resolution(-90061, 60), -1501);
}
