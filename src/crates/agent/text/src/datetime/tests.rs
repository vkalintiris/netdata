// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected values were produced by the C build.

use super::*;

const T: u64 = 1_714_979_289_123_456;

#[test]
fn printing() {
    assert_eq!(rfc3339(T, 2, true), "2024-05-06T07:08:09.12Z");
    assert_eq!(rfc3339(T, 9, true), "2024-05-06T07:08:09.123456000Z");
    assert_eq!(rfc3339(T - 123_456, 9, true), "2024-05-06T07:08:09Z");
    assert_eq!(
        iso8601(T, Fraction::Milliseconds, true),
        "2024-05-06T07:08:09.123Z"
    );
    assert_eq!(
        iso8601(T - 122_956, Fraction::Milliseconds, true),
        "2024-05-06T07:08:09Z"
    );
    assert_eq!(
        iso8601(T - 122_956, Fraction::Microseconds, true),
        "2024-05-06T07:08:09.000500Z"
    );
    assert_eq!(rfc7231_ut(T), "Mon, 06 May 2024 07:08:09 GMT");
    assert_eq!(rfc7231(0), "Thu, 01 Jan 1970 00:00:00 GMT");
    assert_eq!(rfc7231(i64::MAX), "");
    assert_eq!(date(2014, 4, 1, 3, 28, 20), "2014-04-01 03:28:20");
    assert_eq!(js_date(2014, 4, 1, 3, 28, 20), "Date(2014,4,1,3,28,20)");
}

#[test]
fn parsing() {
    let cases: &[(&str, Option<(u64, usize)>)] = &[
        ("2024-05-06T07:08:09Z", Some((1_714_979_289_000_000, 20))),
        (
            "2024-05-06T07:08:09.123456789+05:30",
            Some((1_714_959_489_123_456, 35)),
        ),
        (
            "2024-5-6T7:8:9.1-02:00 tail",
            Some((1_714_986_489_100_000, 22)),
        ),
        ("2024-02-31T23:59:61Z", Some((1_709_424_001_000_000, 20))),
        ("1969-12-31T23:59:59Z", Some((u64::MAX - 999_999, 20))),
        ("2024-05-06 07:08:09Z", None),
        ("2024-05-06T07:08:09", None),
        ("2024-05-06T07:08:09.1234567890Z", None),
    ];
    for &(text, expected) in cases {
        assert_eq!(parse_rfc3339(text), expected, "{text:?}");
    }
}

/// Expected values from `rfc3339_parse_ut()` of glibc 2.41: every `isspace()` byte is skipped before a number.
#[test]
fn parsing_skips_spaces_before_numbers() {
    let at_t = 1_714_979_289_000_000;
    for space in [' ', '\t', '\n', '\x0b', '\x0c', '\r'] {
        for text in [
            format!("{space}2024-05-06T07:08:09Z"),
            format!("2024-05-{space}06T07:08:09Z"),
            format!("2024-05-06T{space}07:08:09Z"),
        ] {
            assert_eq!(parse_rfc3339(&text), Some((at_t, 21)), "{text:?}");
        }
    }
    // not before a literal, the fraction or the zone
    for text in [
        "2024\t-05-06T07:08:09Z",
        "2024-05-06\tT07:08:09Z",
        "2024-05-06T07:08:09\tZ",
        "2024-05-06T07:08:09.\t1Z",
    ] {
        assert_eq!(parse_rfc3339(text), None, "{text:?}");
    }
}

/// Expected values from `rfc3339_datetime_ut()` and `iso8601_datetime_ut()` of the C build. `TZ` holds for a whole
/// process, so the test runs itself again for each POSIX zone string, which needs no zone database.
#[test]
fn local_time() {
    const CHILD: &str = "ND_TEXT_TZ_TEST";
    let zones = [
        (
            "IST-5:30",
            "2024-05-06T12:38:09.12+05:30",
            "2024-05-06T12:38:09.123+05:30",
        ),
        (
            "NST3:30",
            "2024-05-06T03:38:09.12-03:30",
            "2024-05-06T03:38:09.123-03:30",
        ),
        (
            "EEST-3",
            "2024-05-06T10:08:09.12+03:00",
            "2024-05-06T10:08:09.123+03",
        ),
        (
            "UTC0",
            "2024-05-06T07:08:09.12Z",
            "2024-05-06T07:08:09.123Z",
        ),
    ];

    if let Ok(zone) = std::env::var(CHILD) {
        let &(_, with_colon, short) = zones.iter().find(|z| z.0 == zone).unwrap();
        assert_eq!(rfc3339(T, 2, false), with_colon);
        assert_eq!(iso8601(T, Fraction::Milliseconds, false), short);
        return;
    }

    for (zone, ..) in zones {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["datetime::tests::local_time", "--exact"])
            .env("TZ", zone)
            .env(CHILD, zone)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{zone}: {stdout}"
        );
    }
}
