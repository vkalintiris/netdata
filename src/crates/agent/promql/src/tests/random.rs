// SPDX-License-Identifier: GPL-3.0-or-later
//! [`nd_test::Random`] with the shapes that the tests of this crate draw.

pub(crate) struct Random(nd_test::Random);

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        Self(nd_test::Random::new(seed))
    }

    /// Less than `end`.
    pub(crate) fn below(&mut self, end: usize) -> usize {
        self.0.of(0..end as u64) as usize
    }

    /// From `first` to `last`, both too.
    pub(crate) fn within(&mut self, first: i64, last: i64) -> i64 {
        first + self.below((last - first + 1) as usize) as i64
    }

    pub(crate) fn one_in(&mut self, n: u64) -> bool {
        self.0.once_in(n)
    }

    pub(crate) fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }
}
