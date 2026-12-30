// SPDX-License-Identifier: GPL-3.0-or-later
//! The order of the requests for history that wait.
//!
//! Requests that arrived in the same slot of time go by the start of their range, so that charts of a parent get complete
//! together. No request is passed by one of a later slot: the parent gives up a child of which some charts do not go on
//! for ten minutes. Requests without a range go first, as their charts send nothing until they are answered.

use std::{collections::BTreeMap, time::Duration};

use nd_base::Seconds;

pub(super) const SLOT: Duration = Duration::from_secs(30);
/// Requests without a range in a row, before one with a range is served.
pub(super) const EMPTY_IN_A_ROW: u32 = 10;

/// The place of a request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Turn {
    slot: u64,
    after: Seconds,
    /// Unique.
    order: u64,
}

pub(super) struct Turns<T> {
    with_range: BTreeMap<Turn, T>,
    empty: BTreeMap<Turn, T>,
    empty_in_a_row: u32,
    count: u64,
}

impl<T> Default for Turns<T> {
    fn default() -> Self {
        Self {
            with_range: BTreeMap::new(),
            empty: BTreeMap::new(),
            empty_in_a_row: 0,
            count: 0,
        }
    }
}

impl<T> Turns<T> {
    /// For a request that starts at `after`, 0 when it has no range. One that takes the place of an `earlier` one that
    /// still waits does not wait longer for that.
    pub fn turn(&mut self, slot: u64, after: Seconds, earlier: Option<Turn>) -> Turn {
        match earlier {
            Some(earlier) => Turn { after, ..earlier },
            None => {
                self.count += 1;
                Turn {
                    slot,
                    after,
                    order: self.count,
                }
            }
        }
    }
    fn queue(&mut self, turn: Turn) -> &mut BTreeMap<Turn, T> {
        if turn.after == 0 {
            &mut self.empty
        } else {
            &mut self.with_range
        }
    }
    pub fn insert(&mut self, turn: Turn, request: T) {
        self.queue(turn).insert(turn, request);
    }
    pub fn remove(&mut self, turn: Turn) {
        self.queue(turn).remove(&turn);
    }
    /// Takes the next one. Tell [`Self::served`] when it is answered now.
    pub fn pop(&mut self) -> Option<(Turn, T)> {
        let empty_first = self.with_range.is_empty() || self.empty_in_a_row < EMPTY_IN_A_ROW;
        match empty_first && !self.empty.is_empty() {
            true => self.empty.pop_first(),
            false => self.with_range.pop_first(),
        }
    }
    pub fn served(&mut self, turn: Turn) {
        self.empty_in_a_row = match turn.after {
            0 => self.empty_in_a_row.saturating_add(1),
            _ => 0,
        };
    }
    pub fn is_empty(&self) -> bool {
        self.with_range.is_empty() && self.empty.is_empty()
    }
    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        self.with_range.retain(|_, request| keep(request));
        self.empty.retain(|_, request| keep(request));
    }
    pub fn requests(&self) -> impl Iterator<Item = &T> {
        self.with_range.values().chain(self.empty.values())
    }
}
