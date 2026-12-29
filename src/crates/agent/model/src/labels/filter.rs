// SPDX-License-Identifier: GPL-3.0-or-later
//! The `labels` filter of queries: `key:value` words. The words of one key are alternatives, and every key must match.

use nd_text::pattern::{PatternMatch, PrefixMode, Separators, SimplePattern, WEB_SEPARATORS};

use super::Labels;

#[derive(Debug, Clone)]
pub struct LabelFilter {
    /// Each key with its words, in the order given.
    keys: Vec<(Vec<u8>, Vec<SimplePattern>)>,
}

impl LabelFilter {
    /// None when there is nothing to filter: an empty list or `*`. A word without `:` ends the list.
    pub fn new(list: &str) -> Option<Self> {
        if list.is_empty() || list == "*" {
            return None;
        }
        let mut keys: Vec<(Vec<u8>, Vec<SimplePattern>)> = Vec::new();
        for (word, text) in words(list.as_bytes()) {
            let Some(colon) = text.iter().position(|&c| c == b':') else {
                break;
            };
            let key: Vec<u8> = text.iter().copied().take(colon).collect();
            let pattern = SimplePattern::new(word, Separators::None, PrefixMode::Exact, true);
            match keys.iter_mut().find(|(known, _)| *known == key) {
                Some((_, patterns)) => patterns.push(pattern),
                None => keys.push((key, vec![pattern])),
            }
        }
        Some(Self { keys })
    }

    pub fn matches(&self, labels: &Labels) -> bool {
        self.keys.iter().all(|(_, patterns)| {
            patterns
                .iter()
                .map(|pattern| labels.match_pairs(pattern, ':'))
                .find(|verdict| *verdict != PatternMatch::NotMatched)
                == Some(PatternMatch::Positive)
        })
    }
}

/// The words as written, to compile them one by one, each with its plain text: without `!` and escapes.
fn words(list: &[u8]) -> impl Iterator<Item = (&[u8], Vec<u8>)> {
    let is_separator = |c: &u8| WEB_SEPARATORS.as_bytes().contains(c);
    let mut rest = list;
    std::iter::from_fn(move || {
        loop {
            let start = rest.iter().position(|c| !is_separator(c))?;
            let word = rest.get(start..)?;
            let negation = usize::from(word.first() == Some(&b'!'));
            let mut text = Vec::new();
            let mut escaped = false;
            let mut length = negation;
            for c in word.iter().skip(negation) {
                if *c == b'\\' && !escaped {
                    escaped = true;
                } else if is_separator(c) && !escaped {
                    break;
                } else {
                    text.push(*c);
                    escaped = false;
                }
                length += 1;
            }
            let (word, after) = word.split_at_checked(length)?;
            rest = after;
            if !text.is_empty() {
                return Some((word, text));
            }
        }
    })
}
