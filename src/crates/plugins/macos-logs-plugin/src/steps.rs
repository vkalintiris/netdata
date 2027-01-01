// SPDX-License-Identifier: GPL-3.0-or-later
//! Cuts the window of a query into steps.
//!
//! The store finds any time quickly when it reads forward, and never when it reads backward. So a window of the past is read
//! from its end to its start in steps, each of them forward, and its entries are turned around in memory. Steps also end a
//! search for entries that do not exist, which nothing can interrupt.

use std::time::Duration;

use logs_query::Direction;

/// A stretch of time in microseconds. Both ends belong to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub after: u64,
    pub before: u64,
}

/// A step that is held in memory has at most so many entries, unless it is the shortest.
pub const MOST_ENTRIES: usize = 32_768;
const FIRST: u64 = 2_000_000;
const SHORTEST: u64 = 1_000;

/// The steps of a window, in the order of the direction. Their length follows what the last one had and how long it took.
#[derive(Debug)]
pub struct Steps {
    left: Option<Span>,
    direction: Direction,
    length: u64,
}

impl Steps {
    pub fn new(window: Span, direction: Direction) -> Self {
        Self {
            left: (window.after <= window.before).then_some(window),
            direction,
            length: FIRST,
        }
    }

    /// One step for the whole window.
    pub fn whole(window: Span, direction: Direction) -> Self {
        Self {
            length: u64::MAX,
            ..Self::new(window, direction)
        }
    }

    /// The step to read now: the same one until it is done or too long.
    pub fn current(&self) -> Option<Span> {
        let left = self.left?;
        let more = self.length.max(1) - 1;
        Some(match self.direction {
            Direction::Forward => Span {
                before: left.before.min(left.after.saturating_add(more)),
                ..left
            },
            Direction::Backward => Span {
                after: left.after.max(left.before.saturating_sub(more)),
                ..left
            },
        })
    }

    /// The current step was read, and had so many entries.
    pub fn done(&mut self, entries: usize, took: Duration) {
        let (Some(left), Some(step)) = (self.left, self.current()) else {
            return;
        };
        let (after, before) = match self.direction {
            Direction::Forward => (step.before.checked_add(1), Some(left.before)),
            Direction::Backward => (Some(left.after), step.after.checked_sub(1)),
        };
        self.left = after
            .zip(before)
            .filter(|(after, before)| after <= before)
            .map(|(after, before)| Span { after, before });

        // To start a step takes up to a tenth of a second. One of a second would be felt when somebody cancels.
        let took = took.as_millis();
        self.length = if entries < MOST_ENTRIES / 16 && took < 150 {
            self.length.saturating_mul(8)
        } else if entries < MOST_ENTRIES / 3 && took < 400 {
            self.length.saturating_mul(2)
        } else if entries > MOST_ENTRIES / 8 * 7 || took > 1000 {
            (self.length / 2).max(SHORTEST)
        } else {
            self.length
        };
    }

    /// Whether the current step may be left when it has too many entries.
    pub fn can_shrink(&self) -> bool {
        self.length > SHORTEST
    }

    /// The current step has too many entries: those up to `reached` are as many as one may have.
    pub fn shrink(&mut self, reached: u64) {
        let Some(step) = self.current() else { return };
        let held = reached.saturating_sub(step.after);
        self.length = held.min(self.length).div_euclid(2).max(SHORTEST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Span = Span {
        after: 1_000,
        before: 100_000_000,
    };
    const QUICK: Duration = Duration::from_millis(10);

    #[test]
    fn steps_cover_the_window_once() {
        for direction in [Direction::Forward, Direction::Backward] {
            let mut steps = Steps::new(WINDOW, direction);
            let mut spans = Vec::new();
            while let Some(span) = steps.current() {
                spans.push(span);
                steps.done(20_000, QUICK);
            }
            assert_eq!(spans.len(), 50);
            if direction == Direction::Backward {
                assert_eq!(spans[0].before, WINDOW.before);
                spans.reverse();
            }
            assert_eq!(spans[0].after, WINDOW.after);
            assert_eq!(spans[49].before, WINDOW.before);
            let is_next = |pair: &[Span]| pair[0].before + 1 == pair[1].after;
            assert!(spans.windows(2).all(is_next));
        }
        let whole = Steps::whole(WINDOW, Direction::Forward);
        assert_eq!(whole.current(), Some(WINDOW));
    }

    #[test]
    fn the_length_follows_the_log() {
        let mut steps = Steps::new(
            Span {
                after: 0,
                before: u64::MAX / 2,
            },
            Direction::Backward,
        );
        let length = |steps: &Steps| {
            let step = steps.current().unwrap();
            step.before - step.after + 1
        };
        assert_eq!(length(&steps), FIRST);
        steps.done(0, QUICK);
        assert_eq!(length(&steps), 8 * FIRST);
        steps.done(10_000, QUICK);
        assert_eq!(length(&steps), 16 * FIRST);
        steps.done(0, Duration::from_secs(2));
        assert_eq!(length(&steps), 8 * FIRST);

        // the limit was reached a hundredth of a second after the start
        let step = steps.current().unwrap();
        steps.shrink(step.after + 10_000);
        assert_eq!(length(&steps), 5_000);
        // the end stays where it was
        assert_eq!(steps.current().unwrap().before, step.before);
        steps.shrink(steps.current().unwrap().after);
        assert_eq!(length(&steps), SHORTEST);
        assert!(!steps.can_shrink());
    }

    #[test]
    fn a_window_at_the_edge_of_time_ends() {
        for (after, before) in [(0, 0), (0, 1), (u64::MAX, u64::MAX), (2, 1)] {
            for direction in [Direction::Forward, Direction::Backward] {
                let mut steps = Steps::new(Span { after, before }, direction);
                steps.done(0, QUICK);
                assert_eq!(steps.current(), None);
            }
        }
    }
}
