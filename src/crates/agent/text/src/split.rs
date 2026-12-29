// SPDX-License-Identifier: GPL-3.0-or-later
//! The word splitter of the plugins protocol, streaming, configuration and query parameters
//! (`quoted_strings_splitter()`).

use crate::cstr::{at, is_space};

/// The most words of a protocol line (`PLUGINSD_MAX_WORDS`).
pub const PLUGINSD_MAX_WORDS: usize = 30;

/// Which bytes separate words.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Delimiters {
    /// `isspace_map_whitespace`.
    Whitespace,
    /// White space and `=`.
    Pluginsd,
    /// White space and `,`.
    Config,
    /// `,` and `|`.
    GroupByLabel,
    /// `:`.
    DyncfgId,
}

impl Delimiters {
    pub fn contains(self, c: u8) -> bool {
        match self {
            Self::Whitespace => is_space(c),
            Self::Pluginsd => is_space(c) || c == b'=',
            Self::Config => is_space(c) || c == b',',
            Self::GroupByLabel => c == b',' || c == b'|',
            Self::DyncfgId => c == b':',
        }
    }
}

/// Splits `line` into at most `max_words` words, which borrow from it. A word may be quoted with `'` or `"`.
///
/// The line is edited in place, exactly as C does it: delimiters after a word become NUL, and a closing quote
/// becomes a space (so with [`Delimiters::GroupByLabel`] and [`Delimiters::DyncfgId`], where a space does not
/// delimit, the space stays in the word). A backslash keeps the next byte from ending the word, and stays in it.
pub fn split(line: &mut [u8], delimiters: Delimiters, max_words: usize) -> Vec<&[u8]> {
    if max_words == 0 {
        return Vec::new();
    }
    let mut s = 0;
    while at(line, s) != 0 && delimiters.contains(line[s]) {
        s += 1;
    }
    if at(line, s) == 0 {
        return Vec::new();
    }

    let mut quote = 0;
    if matches!(line[s], b'\'' | b'"') {
        quote = line[s];
        s += 1;
    }

    let mut starts = Vec::with_capacity(max_words.min(PLUGINSD_MAX_WORDS));
    starts.push(s);

    while at(line, s) != 0 {
        let c = line[s];
        if c == b'\\' && at(line, s + 1) != 0 {
            s += 2;
        } else if c == quote {
            quote = 0;
            line[s] = b' ';
        } else if quote == 0 && delimiters.contains(c) {
            line[s] = 0;
            s += 1;
            while at(line, s) != 0 && delimiters.contains(line[s]) {
                s += 1;
            }
            if matches!(at(line, s), b'\'' | b'"') {
                quote = line[s];
                s += 1;
            }
            if at(line, s) == 0 || starts.len() >= max_words {
                break;
            }
            starts.push(s);
        } else {
            s += 1;
        }
    }

    let line: &[u8] = line;
    starts
        .into_iter()
        .map(|start| crate::cstr::until_nul(&line[start.min(line.len())..]))
        .collect()
}

/// `line_splitter_reconstruct_line()`: the words, each between single quotes. False when there are none.
pub fn reconstruct_line(out: &mut Vec<u8>, words: &[&[u8]]) -> bool {
    for (i, word) in words.iter().enumerate() {
        if i != 0 {
            out.push(b' ');
        }
        out.push(b'\'');
        out.extend_from_slice(word);
        out.push(b'\'');
    }
    !words.is_empty()
}

#[cfg(test)]
mod tests;
