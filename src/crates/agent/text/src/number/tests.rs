// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected values were printed by the functions of `buffer.h` and `inlined.h` of the C build.

use super::*;

fn text(f: impl FnOnce(&mut Vec<u8>)) -> String {
    let mut out = Vec::new();
    f(&mut out);
    String::from_utf8(out).unwrap()
}

#[test]
fn doubles() {
    use NumberEncoding::{Base64, Decimal, Hex};
    let cases: &[(f64, &str, &str, &str, &str)] = &[
        (0.0, "0", "0.0000000", "%0", "@A"),
        (-0.0, "0", "-0.0000000", "%8000000000000000", "@IAAAAAAAAAA"),
        (
            -1.5,
            "-1.5",
            "-1.5000000",
            "%BFF8000000000000",
            "@L/4AAAAAAAA",
        ),
        (
            1e-7,
            "0.0000001",
            "0.0000001",
            "%3E7AD7F29ABCAF48",
            "@D561/KavK9I",
        ),
        (
            15e-8,
            "0.0000002",
            "0.0000001",
            "%3E8421F5F40D8376",
            "@D6EIfX0DYN2",
        ),
        (
            99.999999995,
            "100",
            "100.0000000",
            "%4058FFFFFFFAA19C",
            "@EBY////+qGc",
        ),
        (
            2e18,
            "2e+18",
            "2000000000000000000.0000000",
            "%43BBC16D674EC800",
            "@EO7wW1nTsgA",
        ),
        (
            9.123456789012346e45,
            "9.123456789012346128e+45",
            "9123456789012346027547770874774860963711549440.0000000",
            "%497991C25C9E4309",
            "@El5kcJcnkMJ",
        ),
        (
            1234567.89012345,
            "1234567.8901234",
            "1234567.8901234",
            "%4132D687E3DF2163",
            "@EEy1ofj3yFj",
        ),
        (
            f64::NAN,
            "null",
            "null",
            "%7FF8000000000000",
            "@H/4AAAAAAAA",
        ),
        (
            f64::INFINITY,
            "null",
            "null",
            "%7FF0000000000000",
            "@H/wAAAAAAAA",
        ),
    ];
    for &(v, decimal, fixed, hex, base64) in cases {
        assert_eq!(text(|o| print_f64_encoded(o, Decimal, v)), decimal);
        assert_eq!(text(|o| print_f64_fixed(o, v)), fixed);
        assert_eq!(text(|o| print_f64_encoded(o, Hex, v)), hex);
        assert_eq!(text(|o| print_f64_encoded(o, Base64, v)), base64);
    }
}

#[test]
fn integers_and_round_trips() {
    use NumberEncoding::{Base64, Decimal, Hex};
    assert_eq!(
        text(|o| print_u64_encoded(o, Base64, 1_676_071_986)),
        "#Bj5tQy"
    );
    assert_eq!(
        text(|o| print_u64_hex_full(o, 1_676_071_986)),
        "0x0000000063E6D432"
    );
    assert_eq!(
        text(|o| print_i64_encoded(o, Base64, i64::MIN)),
        "-#IAAAAAAAAAA"
    );
    assert_eq!(text(|o| print_i64_encoded(o, Hex, -1)), "-0x1");
    for v in [0, 1, i64::MAX, i64::MIN, -1_676_071_986] {
        for e in [Decimal, Hex, Base64] {
            assert_eq!(
                str2ll_encoded(text(|o| print_i64_encoded(o, e, v)).as_bytes()),
                v
            );
        }
    }
}

// The table of `buffer_unittest()`.
#[test]
fn signed_parsing_wraps() {
    let cases: &[(&str, i64)] = &[
        ("-0", 0),
        ("9223372036854775808", i64::MIN),
        ("-9223372036854775809", i64::MAX),
        ("#IAAAAAAAAAA", i64::MIN),
        ("-#IAAAAAAAAAB", i64::MAX),
        ("18446744073709551615", -1),
        ("-18446744073709551615", 1),
        ("18446744073709551616", 0),
        ("0x10000000000000000", 0),
        ("#QAAAAAAAAAA", 0),
        (" 9223372036854775808", i64::MIN),
        (" -9223372036854775808", 0),
        ("- 9223372036854775808", i64::MIN),
        (" 0x8000000000000000", 0),
        ("-#IAAAAAAAAAA!suffix", i64::MIN),
        ("-", 0),
        ("+1", 0),
        ("--1", 0),
        ("-0x", 0),
    ];
    for &(s, v) in cases {
        assert_eq!(str2ll_encoded(s.as_bytes()), v, "{s:?}");
    }
}

#[test]
fn str2ndd_quirks() {
    // (input, str2ndd value and end, strtod value and end)
    let cases: &[(&str, f64, usize, f64, usize)] = &[
        ("1.5", 1.5, 3, 1.5, 3),
        ("-12.25e2", -1225.0, 8, -1225.0, 8),
        ("- 5", -5.0, 2, 0.0, 0),
        ("1. 5", 1.5, 3, 1.0, 2),
        ("  +12abc", 12.0, 5, 12.0, 5),
        ("1e", 1.0, 1, 1.0, 1),
        ("0x1.8p1", 0.0, 1, 3.0, 7),
        (".5", 0.5, 2, 0.5, 2),
    ];
    for &(s, ndd, ndd_end, std, std_end) in cases {
        assert_eq!(str2ndd(s.as_bytes()), (ndd, ndd_end), "{s:?}");
        assert_eq!(strtod(s.as_bytes()), (std, std_end), "{s:?}");
    }
    assert!(str2ndd(b"nan").0.is_nan());
    // `null` consumes three bytes
    assert_eq!(str2ndd(b"null").1, 3);
    assert_eq!(str2ndd(b"-inf"), (-0.0, 1));
    assert_eq!(str2ndd_encoded(b"@D/4AAAAAAAA").0, 1.5);
    assert_eq!(str2ndd_encoded(b"%3FF8000000000000").0, 1.5);
    assert_eq!(str2ndd_encoded(b"-#Bj5tQy").0, -1_676_071_986.0);
}

#[test]
fn point_flags() {
    let flags = |v: u32, anomaly| text(|o| print_sn_flags(o, SnFlags(v), anomaly));
    assert_eq!(flags(0, true), "''");
    assert_eq!(flags(1 << 26, true), "E");
    assert_eq!(flags(3 << 24, true), "AR");
    assert_eq!(flags(3 << 24, false), "R");
}
