// SPDX-License-Identifier: GPL-3.0-or-later
//! The rows of the answer, one after another, and what each says besides its value.

use nd_base::{Seconds, SnFlags, StoragePoint};

use super::Samples;
use super::points::{Point, Run};
use crate::flags::{DimFlags, ValueFlags};
use crate::stats::Stats;
use crate::window::Window;

/// The end of the point before, from which a line goes to the next.
pub(super) struct Previous {
    pub end: Seconds,
    pub value: f64,
}

impl Previous {
    pub const NONE: Self = Self {
        end: 0,
        value: f64::NAN,
    };

    pub fn of(point: &Point) -> Self {
        Self {
            end: point.end(),
            value: point.value,
        }
    }
}

/// The row that is being filled, and those that are done.
pub(super) struct Rows<'a> {
    window: &'a Window,
    done: &'a mut Samples,
    /// The seconds of the row are those after `start` up to `end`.
    pub start: Seconds,
    pub end: Seconds,
    /// The end of the last row that is asked for now.
    pub until: Seconds,
    reset: bool,
    /// The collected samples behind its evidence, and how many of them are anomalous.
    samples: u64,
    anomalous: u64,
}

impl<'a> Rows<'a> {
    pub fn new(window: &'a Window, done: &'a mut Samples) -> Self {
        let end = window.row_time(0);
        Self {
            window,
            done,
            start: end - window.update_every,
            end,
            until: end,
            reset: false,
            samples: 0,
            anomalous: 0,
        }
    }

    pub fn are_done(&self) -> bool {
        self.start >= self.until
    }

    /// Whether the point ends in this row.
    pub fn has_end_of(&self, point: &Point) -> bool {
        (self.start + 1..=self.end).contains(&point.end())
    }

    /// The row got this value of the point. `last`: no later row gets one.
    pub fn count(&mut self, point: &Point, value: f64, last: bool) {
        self.note(point, value);
        if !point.given {
            self.done.stats.merge(&Stats::of(&point.stored));
        }
        self.add_evidence(point, last);
    }

    /// The same as [`count`](Self::count) for a point of a run: the row got the whole of it, and no other row gets any.
    #[inline]
    pub fn count_whole(&mut self, run: &Run, stored: &StoragePoint, value: f64) {
        self.note(&run.point(stored), value);
        self.done.stats.merge(&Stats::of(stored));
        self.reset |= stored.flags.contains(SnFlags::RESET);
        self.samples += u64::from(stored.count);
        self.anomalous += u64::from(stored.anomaly_count);
    }

    /// Keeps what the row got for the tests, which explain rows with it.
    #[cfg(test)]
    fn note(&mut self, point: &Point, value: f64) {
        let got = super::tests::Got::new(self.end, point, value);
        self.done.got.push(got);
    }

    #[cfg(not(test))]
    fn note(&mut self, _: &Point, _: f64) {}

    /// Without a value, for a sample that only gave the row before a line to it.
    pub fn add_evidence(&mut self, point: &Point, last: bool) {
        self.reset |= last && point.stored.flags.contains(SnFlags::RESET);
        if last || point.tier != 0 {
            self.samples += u64::from(point.stored.count);
            self.anomalous += u64::from(point.stored.anomaly_count);
        }
    }

    pub fn mark_nonzero(&mut self) {
        self.done.status |= DimFlags::NONZERO;
    }

    /// Ends the row with this value, if it has one, and goes on to the next.
    pub fn close(&mut self, value: Option<f64>) {
        let mut flags = ValueFlags::empty();
        flags.set(ValueFlags::RESET, self.reset);
        flags.set(ValueFlags::EMPTY, value.is_none());
        let anomaly = if self.samples == 0 {
            0.0
        } else {
            self.anomalous as f64 * 100.0 / self.samples as f64
        };
        self.done.push(value.unwrap_or(0.0), anomaly, flags);
        (self.reset, self.samples, self.anomalous) = (false, 0, 0);
        self.start = self.end;
        self.end += self.window.update_every;
    }
}
