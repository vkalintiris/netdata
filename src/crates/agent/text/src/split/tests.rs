// SPDX-License-Identifier: GPL-3.0-or-later
//! Words printed by `quoted_strings_splitter()` of the C build.

use super::*;
use Delimiters::{Config, DyncfgId, GroupByLabel, Pluginsd, Whitespace};

#[test]
fn words() {
    let cases: &[(Delimiters, usize, &str, &[&str])] = &[
        (
            Whitespace,
            30,
            "  CHART 'a b' \"c\" d",
            &["CHART", "a b", "c", "d"],
        ),
        (Pluginsd, 30, "SET a=5", &["SET", "a", "5"]),
        (Config, 3, "a, b,c,d", &["a", "b", "c"]),
        (GroupByLabel, 30, "'ab',d|e", &["ab ", "d", "e"]),
        (DyncfgId, 30, "a:'b c':d", &["a", "b c ", "d"]),
        (Whitespace, 30, "''", &[""]),
        (Whitespace, 30, "'", &[""]),
        (Whitespace, 30, "a\\ b c", &["a\\ b", "c"]),
        (Whitespace, 30, "   ", &[]),
        (Whitespace, 0, "a", &[]),
    ];
    for &(delimiters, max, line, expected) in cases {
        let mut buf = line.as_bytes().to_vec();
        let words = split(&mut buf, delimiters, max);
        let expected: Vec<&[u8]> = expected.iter().map(|w| w.as_bytes()).collect();
        assert_eq!(words, expected, "{line:?}");
    }
}

#[test]
fn reconstruct() {
    let mut out = Vec::new();
    assert!(reconstruct_line(&mut out, &[b"a b", b""]));
    assert_eq!(out, b"'a b' ''");
    assert!(!reconstruct_line(&mut out, &[]));
}
