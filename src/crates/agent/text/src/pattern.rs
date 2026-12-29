// SPDX-License-Identifier: GPL-3.0-or-later
//! Simple patterns: a list of words with `*` wildcards and `!` negation. The first word that matches decides.
//!
//! The matching is the daemon's, not a general glob: each wildcard takes the first occurrence of the text that
//! follows it, without backtracking.

use crate::cstr::{at, is_space, until_nul};

/// The separators of lists in web requests and configuration (`SIMPLE_PATTERN_DEFAULT_WEB_SEPARATORS`).
pub const WEB_SEPARATORS: &str = ",|\t\r\n\x0c\x0b";

/// Longest chain of wildcards in one word.
const MAX_SEGMENTS: usize = 1000;

/// How a word without a `*` is compared.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PrefixMode {
    #[default]
    Exact,
    Prefix,
    Suffix,
    Substring,
}

/// What splits the list into words.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Separators<'a> {
    #[default]
    Whitespace,
    /// Any byte of the string. An empty string means whitespace.
    Set(&'a str),
    /// The whole list is one word.
    None,
}

impl Separators<'_> {
    fn table(self) -> [bool; 256] {
        let mut table = [false; 256];
        match self {
            Self::None => {}
            Self::Set(s) if !until_nul(s.as_bytes()).is_empty() => {
                for &c in until_nul(s.as_bytes()) {
                    table[usize::from(c)] = true;
                }
            }
            _ => {
                for c in 0..=255u8 {
                    table[usize::from(c)] = is_space(c);
                }
            }
        }
        table
    }
}

/// The verdict of a pattern on a string.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PatternMatch {
    NotMatched,
    /// A `!word` matched.
    Negative,
    Positive,
}

#[derive(Debug, Clone)]
struct Segment {
    text: Vec<u8>,
    mode: PrefixMode,
}

#[derive(Debug, Clone)]
struct Word {
    negative: bool,
    /// Never empty. A wildcard inside the word starts a new segment.
    segments: Vec<Segment>,
}

/// A compiled list of words.
#[derive(Debug, Clone)]
pub struct SimplePattern {
    words: Vec<Word>,
    case_sensitive: bool,
}

fn parse_word(word: &[u8], default_mode: PrefixMode) -> Vec<Segment> {
    // cut after each inner asterisk: the next segment starts with that same asterisk
    let mut pieces = Vec::new();
    let mut start = 0;
    loop {
        let mut c = start;
        while at(word, c) == b'*' {
            c += 1;
        }
        while at(word, c) != 0 && at(word, c) != b'*' {
            c += 1;
        }
        if at(word, c) == b'*' && at(word, c + 1) != 0 {
            pieces.push(&word[start..=c]);
            if pieces.len() > MAX_SEGMENTS - 1 {
                // C stops here, and drops the rest of the word
                break;
            }
            start = c;
        } else {
            pieces.push(&word[start..]);
            break;
        }
    }

    pieces
        .into_iter()
        .map(|p| {
            let (text, mode) = match p {
                [b'*', inner @ .., b'*'] => (inner, PrefixMode::Substring),
                [b'*', rest @ ..] => (rest, PrefixMode::Suffix),
                [rest @ .., b'*'] => (rest, PrefixMode::Prefix),
                _ => (p, default_mode),
            };
            let mode = if text.is_empty() {
                PrefixMode::Substring
            } else {
                mode
            };
            Segment {
                text: text.to_vec(),
                mode,
            }
        })
        .collect()
}

/// The parts of a string covered by wildcards, collected while matching. `size` counts the terminating NUL of C.
struct Wildcarded<'a> {
    out: &'a mut Vec<u8>,
    size: usize,
}

impl Wildcarded<'_> {
    fn add(&mut self, matched: &[u8], matched_size: usize) {
        if self.size == 0 || matched.is_empty() || matched_size == 0 {
            return;
        }
        let len = matched_size.min(self.size - 1).min(matched.len());
        if len != 0 {
            self.out.extend_from_slice(&matched[..len]);
            self.size -= len;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8], case_sensitive: bool) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len())
        .find(|&i| equal(&haystack[i..i + needle.len()], needle, case_sensitive))
}

fn equal(a: &[u8], b: &[u8], case_sensitive: bool) -> bool {
    if case_sensitive {
        a == b
    } else {
        a.eq_ignore_ascii_case(b)
    }
}

impl Word {
    fn matches(&self, mut s: &[u8], case_sensitive: bool, w: &mut Wildcarded<'_>) -> bool {
        for (i, seg) in self.segments.iter().enumerate() {
            let last = i + 1 == self.segments.len();
            let n = seg.text.len();
            if n > s.len() {
                return false;
            }
            match seg.mode {
                PrefixMode::Exact => return last && equal(s, &seg.text, case_sensitive),
                PrefixMode::Suffix => {
                    if !equal(&s[s.len() - n..], &seg.text, case_sensitive) {
                        return false;
                    }
                    w.add(s, s.len() - n);
                    return last;
                }
                PrefixMode::Prefix => {
                    if !equal(&s[..n], &seg.text, case_sensitive) {
                        return false;
                    }
                    s = &s[n..];
                    if last {
                        w.add(s, s.len());
                        return true;
                    }
                }
                PrefixMode::Substring => {
                    if n == 0 {
                        return true;
                    }
                    let Some(pos) = find(s, &seg.text, case_sensitive) else {
                        return false;
                    };
                    w.add(s, pos);
                    s = &s[pos + n..];
                    if last {
                        w.add(s, s.len());
                        return true;
                    }
                }
            }
        }
        false
    }
}

impl SimplePattern {
    /// `simple_pattern_create()`. `default_mode` applies to the words without a `*`; `Substring` applies to the
    /// first and last segment of every word. A backslash keeps a separator inside a word.
    pub fn new(
        list: impl AsRef<[u8]>,
        separators: Separators<'_>,
        default_mode: PrefixMode,
        case_sensitive: bool,
    ) -> Self {
        let list = until_nul(list.as_ref());
        let is_separator = separators.table();
        let mut words = Vec::new();
        let mut s = 0;

        while s < list.len() {
            while s < list.len() && is_separator[usize::from(list[s])] {
                s += 1;
            }
            let negative = at(list, s) == b'!';
            if negative {
                s += 1;
            }
            if s >= list.len() {
                break;
            }

            let mut word = Vec::new();
            let mut escape = false;
            while s < list.len() {
                let c = list[s];
                s += 1;
                if c == b'\\' && !escape {
                    escape = true;
                } else {
                    if is_separator[usize::from(c)] && !escape {
                        break;
                    }
                    word.push(c);
                    escape = false;
                }
            }
            if word.is_empty() {
                continue;
            }

            let mut segments = parse_word(&word, default_mode);
            if default_mode == PrefixMode::Substring {
                let last = segments.len() - 1;
                segments[0].mode = PrefixMode::Substring;
                segments[last].mode = PrefixMode::Substring;
            }
            words.push(Word { negative, segments });
        }

        Self {
            words,
            case_sensitive,
        }
    }

    /// The patterns of configuration values (`string_to_simple_pattern*()`): web separators, and nothing at all
    /// for an empty value or `*`.
    pub fn from_config(
        value: &str,
        default_mode: PrefixMode,
        case_sensitive: bool,
    ) -> Option<Self> {
        let v = until_nul(value.as_bytes());
        (!v.is_empty() && v != b"*").then(|| {
            Self::new(
                v,
                Separators::Set(WEB_SEPARATORS),
                default_mode,
                case_sensitive,
            )
        })
    }

    /// True when the list has no words.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    fn evaluate(&self, s: &[u8], wildcarded: &mut Vec<u8>, size: usize) -> PatternMatch {
        for word in &self.words {
            wildcarded.clear();
            let mut w = Wildcarded {
                out: wildcarded,
                size,
            };
            if word.matches(s, self.case_sensitive, &mut w) {
                return if word.negative {
                    PatternMatch::Negative
                } else {
                    PatternMatch::Positive
                };
            }
        }
        PatternMatch::NotMatched
    }

    /// The verdict on `s`. An empty string matches nothing.
    pub fn check(&self, s: impl AsRef<[u8]>) -> PatternMatch {
        self.check_extract(s, &mut Vec::new(), 0)
    }

    /// True when a positive word matches.
    pub fn matches(&self, s: impl AsRef<[u8]>) -> bool {
        self.check(s) == PatternMatch::Positive
    }

    /// Like [`Self::check`], and fills `wildcarded` with what the `*`s of the deciding word covered, limited to
    /// `size - 1` bytes (the C buffer size). Without a match it holds what the last word collected before failing.
    pub fn check_extract(
        &self,
        s: impl AsRef<[u8]>,
        wildcarded: &mut Vec<u8>,
        size: usize,
    ) -> PatternMatch {
        let s = until_nul(s.as_ref());
        wildcarded.clear();
        if s.is_empty() {
            return PatternMatch::NotMatched;
        }
        self.evaluate(s, wildcarded, size)
    }

    /// `simple_pattern_is_potential_name()`: whether the pattern could match a DNS name rather than only
    /// addresses, so that reverse lookups are worth doing.
    pub fn is_potential_name(&self) -> bool {
        let (mut alpha, mut colon, mut wildcards) = (false, false, false);
        for word in &self.words {
            if !word.segments[0].text.is_empty() {
                for seg in &word.segments {
                    let text = &seg.text;
                    if text.is_empty() || (seg.mode == PrefixMode::Exact && text == b"localhost") {
                        continue;
                    }
                    alpha |= text.iter().any(u8::is_ascii_alphabetic);
                    colon |= text.contains(&b':');
                    wildcards |= seg.mode != PrefixMode::Exact;
                }
            }
            wildcards |= word.segments[0].mode != PrefixMode::Exact;
        }
        (alpha || wildcards) && !colon
    }

    /// The words, when every one is a plain string compared exactly (no wildcard, not negative, case sensitive,
    /// at most `max_len` bytes), so that a hash lookup can replace the matching. `None` otherwise.
    pub fn exact_entries(&self, max_len: usize) -> Option<Vec<&[u8]>> {
        if !self.case_sensitive || self.words.is_empty() {
            return None;
        }
        self.words
            .iter()
            .map(|w| match w.segments.as_slice() {
                [s] if !w.negative && s.mode == PrefixMode::Exact && s.text.len() <= max_len => {
                    Some(&s.text[..])
                }
                _ => None,
            })
            .collect()
    }

    /// The first segment of every word (`simple_pattern_iterate()`).
    pub fn iter_texts(&self) -> impl Iterator<Item = &[u8]> {
        self.words.iter().map(|w| &w.segments[0].text[..])
    }
}

/// `simple_pattern_contains_wildcards()`: whether `s` is more than one plain word.
pub fn contains_wildcards(s: impl AsRef<[u8]>, separators: Separators<'_>) -> bool {
    let s = until_nul(s.as_ref());
    if at(s, 0) == b'!' {
        return true;
    }
    let is_separator = separators.table();
    let mut escape = false;
    for &c in s {
        if c == b'\\' && !escape {
            escape = true;
        } else {
            if !escape && (is_separator[usize::from(c)] || c == b'*') {
                return true;
            }
            escape = false;
        }
    }
    false
}

#[cfg(test)]
mod tests;
