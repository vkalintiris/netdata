// SPDX-License-Identifier: GPL-3.0-or-later
//! Full text search: `error|warning|!debug`.
//!
//! `|` separates patterns, `!` excludes, `*` stands for any text, and `\` takes the meaning from
//! the character after it. A pattern matches anywhere in the value of a field.

use std::iter::Peekable;
use std::str::Bytes;

/// One pattern of a search, as it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchTerm {
    pub text: Vec<u8>,
    /// Rows with a value that matches are left out.
    pub negative: bool,
}

impl SearchTerm {
    pub fn pattern(&self) -> SearchPattern {
        SearchPattern::substring(self.text.clone(), self.negative)
    }
}

pub fn parse_search(query: &str) -> Vec<SearchTerm> {
    let mut bytes = query.bytes().peekable();
    std::iter::from_fn(|| next_term(&mut bytes)).collect()
}

/// The first of the patterns that matches decides about a value.
#[inline]
pub fn first_match<'a>(patterns: &'a [SearchPattern], value: &[u8]) -> Option<&'a SearchPattern> {
    patterns.iter().find(|pattern| pattern.matches(value))
}

/// Texts that must follow each other in a value. ASCII case does not matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPattern {
    pub parts: Vec<Vec<u8>>,
    pub negative: bool,
}

impl SearchPattern {
    /// `*` in the text stands for anything.
    pub fn substring(pattern: impl Into<Vec<u8>>, negative: bool) -> Self {
        let pattern = pattern.into();
        let parts = pattern
            .split(|byte| *byte == b'*')
            .filter(|part| !part.is_empty())
            .map(|part| part.to_vec())
            .collect();
        Self { parts, negative }
    }

    #[inline]
    pub fn matches(&self, value: &[u8]) -> bool {
        if value.is_empty() {
            return false;
        }
        if self.parts.is_empty() {
            return true;
        }

        let mut haystack = value;
        for part in &self.parts {
            let Some(index) = find_ascii_case_insensitive(haystack, part) else {
                return false;
            };
            haystack = haystack.get(index + part.len()..).unwrap_or_default();
        }
        true
    }
}

fn find_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| {
        window
            .iter()
            .zip(needle)
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
    })
}

fn next_term(bytes: &mut Peekable<Bytes<'_>>) -> Option<SearchTerm> {
    while bytes.peek().is_some() {
        while bytes.next_if_eq(&b'|').is_some() {}
        let negative = bytes.next_if_eq(&b'!').is_some();
        let text = read_text(bytes);
        if !text.is_empty() {
            return Some(SearchTerm { text, negative });
        }
    }
    None
}

fn read_text(bytes: &mut Peekable<Bytes<'_>>) -> Vec<u8> {
    let mut text = Vec::new();
    let mut escaped = false;
    for byte in bytes {
        match byte {
            b'\\' if !escaped => {
                escaped = true;
                continue;
            }
            b'|' if !escaped => break,
            _ => text.push(byte),
        }
        escaped = false;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_is_split_into_terms() {
        let terms = parse_search(r"error||!debug|escaped\|pipe|\!literal|!| a*B");
        let terms: Vec<(&str, bool)> = terms
            .iter()
            .map(|term| (std::str::from_utf8(&term.text).unwrap(), term.negative))
            .collect();
        assert_eq!(
            terms,
            [
                ("error", false),
                ("debug", true),
                ("escaped|pipe", false),
                ("!literal", false),
                (" a*B", false),
            ]
        );
    }

    #[test]
    fn a_pattern_matches_anywhere_and_in_any_case() {
        let matches = |pattern: &str, value: &str| {
            SearchPattern::substring(pattern, false).matches(value.as_bytes())
        };
        assert!(matches("disk", "The Disk is full"));
        assert!(matches("disk*full", "The Disk is full"));
        assert!(!matches("full*disk", "The Disk is full"));
        assert!(matches("*", "x"));
        assert!(!matches("*", ""));
    }
}
