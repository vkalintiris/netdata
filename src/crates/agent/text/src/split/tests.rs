// SPDX-License-Identifier: GPL-3.0-or-later
//! Words printed by `quoted_strings_splitter()` of the C build.

use super::*;
use Delimiters::{Config, DyncfgId, GroupByLabel, Pluginsd, Whitespace, WindowsPaths};

#[test]
fn lines_are_split_into_words_as_c_does() {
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
fn a_backslash_of_windows_paths_escapes_nothing() {
    let line = br#""C:\a b\" "D:\c",e\ f"#;
    let words = |delimiters| {
        let mut buf = line.to_vec();
        split(&mut buf, delimiters, 30)
            .into_iter()
            .map(|word| String::from_utf8_lossy(word).into_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(words(WindowsPaths), [r"C:\a b\", r"D:\c", r"e\", "f"]);
    // as C: the quote after a backslash does not close
    assert_eq!(words(Config), [r#"C:\a b\" "#, r#"D:\c""#, r"e\ f"]);
}

// The iterator against the splitter that edits the line as C does.
#[test]
fn the_iterator_gives_the_words_of_the_splitter() {
    let parts: [&[u8]; 10] = [
        b"a", b" ", b"=", b"\"", b"'", b"\\", b"\t", b"\0", b"\xff", b"c d",
    ];
    const SEED: u64 = 1;
    let mut random = nd_test::Random::new(SEED);
    for _ in 0..20_000 {
        let mut line = Vec::new();
        for _ in 0..random.of(0..40) {
            line.extend_from_slice(parts[random.of(0..parts.len() as u64) as usize]);
        }
        for (delimiters, words) in [
            (Delimiters::Whitespace, Words::whitespace(&line)),
            (Delimiters::Pluginsd, Words::pluginsd(&line)),
        ] {
            let mut edited = line.clone();
            assert_eq!(
                words.collect::<Vec<_>>(),
                split(&mut edited, delimiters, PLUGINSD_MAX_WORDS),
                "seed {SEED}: {delimiters:?} {line:?}"
            );
        }
    }
}
