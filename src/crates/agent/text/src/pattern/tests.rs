// SPDX-License-Identifier: GPL-3.0-or-later
//! The cases of `simple_pattern_unittest()`, and verdicts printed by the C build.

use super::*;
use PatternMatch::{Negative, NotMatched, Positive};
use PrefixMode::{Exact, Substring};

/// List, default mode, case sensitivity, string, verdict, and what the wildcards covered.
type Case = (
    &'static str,
    PrefixMode,
    bool,
    &'static str,
    PatternMatch,
    Option<&'static str>,
);

#[test]
fn c_unittest() {
    let cases: &[Case] = &[
        ("abc*DEF", Exact, true, "abcDEF", Positive, None),
        ("abc*DEF", Exact, true, "abcdef", NotMatched, None),
        ("abc*DEF", Exact, false, "ABCDEF", Positive, None),
        ("*DEF", Exact, true, "xdef", NotMatched, None),
        ("*DEF", Exact, false, "xdef", Positive, None),
        ("abc*", Exact, true, "ABCx", NotMatched, None),
        ("abc*", Exact, false, "ABCx", Positive, None),
        ("a*b*C", Exact, true, "abC", Positive, None),
        ("a*b*C", Exact, true, "aBC", NotMatched, None),
        ("a*b*C", Exact, false, "ABc", Positive, None),
        ("a*b*C", Exact, true, "aBxbC", Positive, Some("Bx")),
        ("a*b*C", Exact, false, "aBxbC", Positive, Some("xb")),
        ("!abc*DEF *", Exact, true, "abcDEF", Negative, None),
        ("!abc*DEF *", Exact, true, "abcdef", Positive, None),
        ("!abc*DEF *", Exact, false, "abcdef", Negative, None),
        ("abc*DEF", Substring, true, "xxabcYYDEFzz", Positive, None),
        ("abc*DEF", Substring, true, "xxabcYYdefzz", NotMatched, None),
        (
            "abc*DEF",
            Substring,
            false,
            "xxabcYYdefzz",
            Positive,
            Some("xxYYzz"),
        ),
        ("*foo* bar", Exact, true, "xxfooyy", Positive, Some("xxyy")),
        ("a\\ b|c*", Exact, true, "a b", NotMatched, None),
        ("ab*cd nomatch", Exact, true, "abXX", NotMatched, None),
    ];
    for &(list, mode, case, s, verdict, wildcarded) in cases {
        let p = SimplePattern::new(list, Separators::Whitespace, mode, case);
        let mut w = Vec::new();
        assert_eq!(p.check_extract(s, &mut w, 100), verdict, "{list:?} {s:?}");
        if let Some(expected) = wildcarded {
            assert_eq!(w, expected.as_bytes(), "{list:?} {s:?}");
        }
    }
}

#[test]
fn extraction_is_bounded_and_words_are_listed() {
    let p = SimplePattern::new("foo*", Separators::Whitespace, Exact, true);
    let mut w = Vec::new();
    assert_eq!(p.check_extract("foobar", &mut w, 3), Positive);
    assert_eq!(w, b"ba");

    let p = SimplePattern::new("a b c", Separators::Whitespace, Exact, true);
    assert_eq!(p.exact_entries(4), Some(vec![&b"a"[..], b"b", b"c"]));
    assert_eq!(p.iter_texts().count(), 3);
    assert_eq!(p.check(""), NotMatched);

    assert!(SimplePattern::from_config("*", Exact, true).is_none());
    let p = SimplePattern::from_config("localhost,10.*,fd*", Exact, true).unwrap();
    assert!(p.is_potential_name() && p.matches("10.0.0.1"));
    assert!(!SimplePattern::new("fe80:*", Separators::Whitespace, Exact, true).is_potential_name());
    assert!(contains_wildcards("a b", Separators::Whitespace));
    assert!(!contains_wildcards("a\\ b", Separators::Whitespace));
    assert!(!contains_wildcards("a b", Separators::None));
}

#[test]
fn many_wildcards_do_not_recurse() {
    let p = SimplePattern::new("a*".repeat(100_000), Separators::Whitespace, Exact, true);
    assert!(p.matches("a".repeat(2000)));
}
