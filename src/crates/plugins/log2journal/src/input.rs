// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines from a stream, read in blocks.

use std::io::{self, Read};

/// A longer line is taken in pieces of this length, each a line of its own.
pub const MAX_LINE: usize = 1024 * 1024;
const BLOCK: usize = 64 * 1024;

pub struct Lines {
    buffer: Vec<u8>,
    /// The bytes that are read and not yet given out.
    start: usize,
    end: usize,
    /// Up to here there is no newline after `start`.
    searched: usize,
    eof: bool,
}

impl Lines {
    pub fn new() -> Self {
        Self {
            buffer: vec![0; MAX_LINE + BLOCK],
            start: 0,
            end: 0,
            searched: 0,
            eof: false,
        }
    }

    /// The next line that is already here, with its newline. None when more has to be read first, or at the end.
    pub fn next_buffered(&mut self) -> Option<&[u8]> {
        let limit = self.end.min(self.start + MAX_LINE);
        let from = self.searched.max(self.start);
        let newline = memchr::memchr(b'\n', self.buffer.get(from..limit)?);
        let next = match newline {
            Some(at) => from + at + 1,
            None if limit - self.start >= MAX_LINE || (self.eof && limit > self.start) => limit,
            None => {
                self.searched = limit;
                return None;
            }
        };
        let line = self.buffer.get(self.start..next);
        self.start = next;
        line
    }

    /// Reads what the stream has. False when it has ended and every line is given out.
    pub fn fill(&mut self, input: &mut impl Read) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }
        self.buffer.copy_within(self.start..self.end, 0);
        self.end -= self.start;
        self.searched = self.searched.saturating_sub(self.start);
        self.start = 0;

        let free = self.buffer.get_mut(self.end..).unwrap_or_default();
        loop {
            match input.read(free) {
                Ok(0) => self.eof = true,
                Ok(read) => self.end += read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
            return Ok(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives at most `step` bytes a time.
    struct Slow<'a>(&'a [u8], usize);

    impl Read for Slow<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.1.min(out.len()).min(self.0.len());
            let (now, later) = self.0.split_at(n);
            out[..n].copy_from_slice(now);
            self.0 = later;
            Ok(n)
        }
    }

    fn lines(input: &[u8], step: usize) -> Vec<Vec<u8>> {
        let mut lines = Lines::new();
        let mut input = Slow(input, step);
        let mut out = Vec::new();
        loop {
            while let Some(line) = lines.next_buffered() {
                out.push(line.to_vec());
            }
            if !lines.fill(&mut input).unwrap() {
                return out;
            }
        }
    }

    #[test]
    fn lines_do_not_depend_on_the_blocks() {
        let input = b"one\n\nthree\nlast";
        for step in [1, 2, 3, 5, 100] {
            assert_eq!(
                lines(input, step),
                [&b"one\n"[..], b"\n", b"three\n", b"last"]
            );
        }
        assert!(lines(b"", 1).is_empty());
    }

    #[test]
    fn a_long_line_comes_in_pieces() {
        let mut input = vec![b'x'; MAX_LINE];
        input.extend_from_slice(b"\n");
        input.extend(vec![b'y'; 2 * MAX_LINE + 3]);
        input.extend_from_slice(b"\nz\n");
        for step in [1000, BLOCK, usize::MAX] {
            let got = lines(&input, step);
            let lengths: Vec<usize> = got.iter().map(Vec::len).collect();
            assert_eq!(lengths, [MAX_LINE, 1, MAX_LINE, MAX_LINE, 4, 2]);
        }
    }
}
