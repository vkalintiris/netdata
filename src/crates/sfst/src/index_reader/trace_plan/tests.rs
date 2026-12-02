//! Tests of the dictionary walk of a high-card field over its decoded key
//! bytes: one search over the whole blob selects exactly the keys a test of
//! each value alone selects.

use super::contains_in_keys;
use crate::ContainsMatcher;

/// The keys laid end to end and their offsets.
fn blob(keys: &[&str]) -> (Vec<u8>, Vec<u32>) {
    let mut blob = Vec::new();
    let mut offsets = vec![0];
    for key in keys {
        blob.extend_from_slice(key.as_bytes());
        offsets.push(blob.len() as u32);
    }
    (blob, offsets)
}

/// The keys whose value (after `f=`) contains `term`, tested one by one.
fn one_by_one(keys: &[&str], term: &str) -> Vec<usize> {
    let matcher = ContainsMatcher::new(term).unwrap();
    let mut hits = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        if matcher.is_match(&key.as_bytes()[2..]) {
            hits.push(i);
        }
    }
    hits
}

#[test]
fn a_search_over_the_blob_selects_what_each_value_selects() {
    let cases: Vec<(&str, Vec<&str>, &str, Vec<usize>)> = vec![
        (
            "a hit per key",
            vec!["f=abc", "f=xbcx", "f=b"],
            "bc",
            vec![0, 1],
        ),
        ("only in the prefixes", vec!["f=x", "f=y"], "f=", vec![]),
        (
            "a match in the prefix hides one in the value",
            vec!["f=a=a"],
            "=a",
            vec![0],
        ),
        ("across two keys", vec!["f=xa", "f=b"], "af", vec![]),
        (
            "across two keys, hiding a hit in the second",
            vec!["f=x=", "f=f=f"],
            "=f",
            vec![1],
        ),
        (
            "across two keys, overlapping a hit in the second",
            vec!["f=xa", "f=af=a"],
            "af=a",
            vec![1],
        ),
        (
            "without case",
            vec!["f=Été", "f=ÉTÉ", "f=ete"],
            "été",
            vec![0, 1],
        ),
        (
            "a sign that folds to an ASCII letter",
            vec!["f=\u{212A}m", "f=km"],
            "KM",
            vec![0, 1],
        ),
        ("empty values", vec!["f=", "f=a", "f="], "a", vec![1]),
        ("the last key", vec!["f=a", "f=zz"], "zz", vec![1]),
    ];
    for (name, keys, term, expected) in cases {
        let (blob, lens) = blob(&keys);
        let matcher = ContainsMatcher::new(term).unwrap();
        let got = contains_in_keys(&matcher, &blob, &lens, 2);
        assert_eq!(
            (&got, &got),
            (&expected, &one_by_one(&keys, term)),
            "{name}"
        );
    }
}

// Generated keys over a small alphabet that makes prefixes, boundaries and
// case variants collide often.
#[test]
fn generated_dictionaries_agree_with_one_test_per_value() {
    const ALPHABET: [&str; 8] = ["a", "A", "b", "=", "f", "é", "É", "\u{212A}"];
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    for _ in 0..500 {
        let mut keys = Vec::new();
        for _ in 0..next(12) {
            let mut key = "f=".to_string();
            for _ in 0..next(6) {
                key.push_str(ALPHABET[next(ALPHABET.len())]);
            }
            keys.push(key);
        }
        let mut term = String::new();
        for _ in 0..1 + next(3) {
            term.push_str(ALPHABET[next(ALPHABET.len())]);
        }
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        let (blob, lens) = blob(&refs);
        let matcher = ContainsMatcher::new(&term).unwrap();
        assert_eq!(
            contains_in_keys(&matcher, &blob, &lens, 2),
            one_by_one(&refs, &term),
            "keys {keys:?}, term {term:?}"
        );
    }
}

/// The resident bytes of this process, from `/proc/self/statm`.
fn resident_bytes() -> u64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: u64 = statm.split_whitespace().nth(1).unwrap().parse().unwrap();
    pages * 4096
}

/// The longest run of `unit` that [`super::CACHED_PROGRAM_MAX`] still
/// keeps, by `fits`.
fn longest_kept(fits: impl Fn(usize) -> bool) -> usize {
    let mut n = 1;
    while fits(n + 1) {
        n += 1;
    }
    n
}

/// A worker thread lives as long as the process, so what it keeps after
/// compiling a request's matchers must stay small however large they are:
/// 48 patterns of about 12 MiB each and 48 long `contains` terms, then as
/// many of the largest matchers the cache keeps as fill it twice.
#[test]
#[ignore = "measures the process's resident memory: run alone"]
fn a_thread_keeps_little_after_compiling_large_matchers() {
    use super::{CACHED_PROGRAM_MAX, MATCHER_CACHE_MAX, PlanMatcher, ValueTest};

    let before = resident_bytes();
    for i in 0..48 {
        let pattern = PlanMatcher::Tokens {
            exact: Vec::new(),
            patterns: vec![format!(r"\w{{200}}x{i}")],
        };
        drop(ValueTest::new(&pattern).unwrap());
        let contains = PlanMatcher::Contains(format!("{i}{}", "k".repeat(20_000)));
        drop(ValueTest::new(&contains).unwrap());
    }
    let large = resident_bytes().saturating_sub(before);

    let words = longest_kept(|n| {
        crate::query::compile_pattern_within(&format!(r"\w{{{n}}}x99"), CACHED_PROGRAM_MAX)
            .is_some()
    });
    let letters = longest_kept(|n| {
        ContainsMatcher::within(&format!("99{}", "k".repeat(n * 64)), CACHED_PROGRAM_MAX).is_some()
    });
    for i in 0..2 * MATCHER_CACHE_MAX {
        let pattern = PlanMatcher::Tokens {
            exact: Vec::new(),
            patterns: vec![format!(r"\w{{{words}}}x{i:02}")],
        };
        drop(ValueTest::new(&pattern).unwrap());
        let contains = PlanMatcher::Contains(format!("{i:02}{}", "k".repeat(letters * 64)));
        drop(ValueTest::new(&contains).unwrap());
    }
    let grown = resident_bytes().saturating_sub(before);
    eprintln!(
        "resident memory grew by {} MiB after the large matchers, {} MiB after filling the \
         cache with \\w{{{words}}} and terms of {} letters",
        large >> 20,
        grown >> 20,
        letters * 64
    );
    assert!(grown < 64 << 20, "the thread keeps {} MiB", grown >> 20);
}
