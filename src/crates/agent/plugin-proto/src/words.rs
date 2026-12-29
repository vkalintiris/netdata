// SPDX-License-Identifier: GPL-3.0-or-later
//! Splitting a line into words, as `quoted_strings_splitter()` does, without touching the line.
//!
//! A quote opens only at the start of a word and the same quote ends it. A backslash keeps the next byte from
//! ending the word, and stays in the word. A NUL byte ends the line. Words past [`MAX_WORDS`] are dropped.

/// The most words a line can have.
pub const MAX_WORDS: usize = 30;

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

/// The words of one line, produced as they are asked for.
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
        if self.count == MAX_WORDS {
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
