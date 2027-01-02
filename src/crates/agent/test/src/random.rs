// SPDX-License-Identifier: GPL-3.0-or-later
use std::ops::Range;

/// Numbers that look random and are the same in each run (xorshift64*). Put the seed into the message of what can fail.
#[derive(Clone, Debug)]
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        // spreads small seeds; zero would stay zero
        Self(
            seed.wrapping_add(1)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                .max(1),
        )
    }

    pub fn number(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// One of `range`, which is not empty.
    pub fn of(&mut self, range: Range<u64>) -> u64 {
        range.start + self.number() % (range.end - range.start)
    }

    /// Less than `end`: an index.
    pub fn below(&mut self, end: usize) -> usize {
        self.of(0..end as u64) as usize
    }

    /// From `first` to `last`, both too.
    pub fn within(&mut self, first: i64, last: i64) -> i64 {
        first + self.of(0..(last - first + 1) as u64) as i64
    }

    pub fn one_of<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len())]
    }

    /// True once in `n` times.
    pub fn once_in(&mut self, n: u64) -> bool {
        self.number().is_multiple_of(n)
    }

    /// From 0 up to 1, without 1.
    pub fn fraction(&mut self) -> f64 {
        (self.number() >> 11) as f64 / (1_u64 << 53) as f64
    }
}
