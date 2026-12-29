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

const PLAIN: u8 = 0;
const SPACE: u8 = 1;
const QUOTE: u8 = 2;
const BACKSLASH: u8 = 3;
const NUL: u8 = 4;

const fn classes(equals_is_space: bool) -> [u8; 256] {
    let mut table = [PLAIN; 256];
    table[b' ' as usize] = SPACE;
    table[b'\t' as usize] = SPACE;
    table[b'\r' as usize] = SPACE;
    table[b'\n' as usize] = SPACE;
    table[0x0b] = SPACE;
    table[0x0c] = SPACE;
    if equals_is_space {
        table[b'=' as usize] = SPACE;
    }
    table[b'\'' as usize] = QUOTE;
    table[b'"' as usize] = QUOTE;
    table[b'\\' as usize] = BACKSLASH;
    table[0] = NUL;
    table
}

static PLUGINSD: [u8; 256] = classes(true);
static WHITESPACE: [u8; 256] = classes(false);

/// The words of a protocol line, borrowed from it and produced as they are asked for.
///
/// It finds the same words as [`split`] with [`Delimiters::Whitespace`] or [`Delimiters::Pluginsd`] and
/// [`PLUGINSD_PLUGINSD_MAX_WORDS`], without editing the line.
#[derive(Clone)]
pub struct Words<'a> {
    rest: &'a [u8],
    count: usize,
    class: &'static [u8; 256],
}

impl<'a> Words<'a> {
    /// The separators of plugins and children: white space and `=`.
    pub fn pluginsd(line: &'a [u8]) -> Self {
        Self {
            rest: line,
            count: 0,
            class: &PLUGINSD,
        }
    }

    /// White space only; what a child uses for the commands of its parent.
    pub fn whitespace(line: &'a [u8]) -> Self {
        Self {
            rest: line,
            count: 0,
            class: &WHITESPACE,
        }
    }

    /// How many words have been returned so far.
    pub fn taken(&self) -> usize {
        self.count
    }

    /// Consumes the remaining words and returns how many the line has in total.
    pub fn total(mut self) -> usize {
        while self.next().is_some() {}
        self.count
    }
}

impl<'a> Iterator for Words<'a> {
    type Item = &'a [u8];

    #[inline]
    fn next(&mut self) -> Option<&'a [u8]> {
        if self.count == PLUGINSD_MAX_WORDS {
            return None;
        }
        let line = self.rest;
        let class = self.class;
        let kind = |i: usize| class[usize::from(line[i])];

        let mut start = 0;
        while start < line.len() && kind(start) == SPACE {
            start += 1;
        }
        if start == line.len() || kind(start) == NUL {
            self.rest = &[];
            return None;
        }

        let mut quote = None;
        if kind(start) == QUOTE {
            quote = Some(line[start]);
            start += 1;
            // Only the first word may be an opening quote with nothing after it.
            if self.count > 0 && (start == line.len() || line[start] == 0) {
                self.rest = &[];
                return None;
            }
        }

        let mut end = start;
        let mut next = line.len();
        loop {
            // the common bytes get the tightest loop
            end += line[end..]
                .iter()
                .position(|&c| class[usize::from(c)] != PLAIN)
                .unwrap_or(line.len() - end);
            if end == line.len() {
                break;
            }
            match kind(end) {
                BACKSLASH if end + 1 < line.len() && line[end + 1] != 0 => end += 2,
                QUOTE if quote == Some(line[end]) => {
                    next = end + 1;
                    break;
                }
                SPACE if quote.is_none() => {
                    next = end + 1;
                    break;
                }
                NUL => break,
                _ => end += 1,
            }
        }

        self.rest = &line[next..];
        self.count += 1;
        Some(&line[start..end])
    }
}

#[cfg(test)]
mod tests;
