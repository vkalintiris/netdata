// SPDX-License-Identifier: GPL-3.0-or-later
//! The table of `url_unittest()`, and results printed by the C build.

use super::*;

#[test]
fn decoding() {
    let cases: &[(&str, usize, Option<&str>)] = &[
        ("plain", 64, Some("plain")),
        ("a+b", 64, Some("a b")),
        ("%2Fapi%2f", 64, Some("/api/")),
        ("%C3%A9", 64, Some("é")),
        ("%C3%A9", 4, Some("é")),
        ("%C3%A9", 3, None),
        ("abcdef", 4, Some("abc")),
        ("abc", 0, None),
        ("%C3xA9", 64, None),
        ("%1g", 64, None),
        ("%4", 64, None),
        ("%00", 64, None),
        ("%C3%28", 64, None),
        ("%E2%82", 64, None),
        ("%C0%AF", 64, None),
        ("%EF%BF%BE", 64, None),
    ];
    for &(url, size, expected) in cases {
        assert_eq!(decode(url, size).as_deref(), expected, "{url:?}");
    }
}

#[test]
fn encoding() {
    assert_eq!(encode("a b+c/é~"), b"a+b%2bc%2f%c3%a9~");
    let mut out = Vec::new();
    key_value_into(&mut out, "k", "");
    assert_eq!(out, b"k=");
}
