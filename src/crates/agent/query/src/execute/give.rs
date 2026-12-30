// SPDX-License-Identifier: GPL-3.0-or-later
//! What a row gets of a point: a value for most time groupings, seconds with a value for those that ask a question.

use nd_base::Seconds;
use nd_timegroup::{Aggregator, Point as GroupPoint, PointMode};

use super::Settings;
use super::points::{Point, Run, total_in};
use super::rows::{Previous, Rows};

pub(super) trait Give {
    /// Rows without any data have an answer too, so all have to be made.
    fn wants_gaps(&self) -> bool;
    /// The point ends inside the row, and is of no other.
    fn whole(&mut self, rows: &mut Rows, point: &Point);
    /// The same for each point of a run.
    fn run(&mut self, rows: &mut Rows, run: &Run) {
        for stored in run.stored {
            self.whole(rows, &run.point(stored));
        }
    }
    /// The point reaches the end of the row, and may have started before it.
    fn share(&mut self, rows: &mut Rows, point: &Point, previous: &Previous);
    /// The next point, this one, starts after the row.
    fn nothing(&mut self, rows: &mut Rows, next: &Point);
    /// The point ends inside this row, and closed the one before.
    fn carry(&mut self, rows: &mut Rows, point: &Point);
    fn close(&mut self, rows: &mut Rows);
}

/// The value of a point at `now`, on the line that comes from the one before. None if there is no such line.
fn on_line(point: &Point, previous: &Previous, now: Seconds) -> Option<f64> {
    let width = point.end() - point.start();
    let line = width > 1
        && previous.end == point.start()
        && point.value.is_finite()
        && previous.value.is_finite();
    line.then(|| {
        let left = (point.end() - now) as f64 / width as f64;
        previous.value + (point.value - previous.value) * (1.0 - left)
    })
}

/// Gives values to be averaged, summed, compared and so on.
pub(super) struct Values<'a> {
    aggregator: &'a mut Aggregator,
    mode: PointMode,
    /// The end of the last sample of tier 0.
    newest: Seconds,
    /// What the rows did not have yet of the total of the point that is shared.
    left: f64,
    nonzero: bool,
}

impl<'a> Values<'a> {
    pub fn new(settings: &Settings, aggregator: &'a mut Aggregator, newest: Seconds) -> Self {
        Self {
            aggregator,
            mode: settings.mode,
            newest,
            left: 0.0,
            nonzero: false,
        }
    }

    fn add(&mut self, rows: &mut Rows, point: &Point, value: f64, last: bool) {
        if value.is_finite() {
            self.nonzero |= value != 0.0;
            self.aggregator.add(value);
            rows.count(point, value, last);
        }
    }
}

impl Give for Values<'_> {
    fn wants_gaps(&self) -> bool {
        false
    }

    fn whole(&mut self, rows: &mut Rows, point: &Point) {
        self.add(rows, point, point.value, true);
    }

    fn run(&mut self, rows: &mut Rows, run: &Run) {
        // as `whole` for each, but the aggregator has them all in one loop
        let nonzero = &mut self.nonzero;
        self.aggregator
            .extend(run.stored.iter().filter_map(|stored| {
                let value = run.value_of(stored);
                if !value.is_finite() {
                    return None;
                }
                *nonzero |= value != 0.0;
                rows.count_whole(run, stored, value);
                Some(value)
            }));
    }

    fn share(&mut self, rows: &mut Rows, point: &Point, previous: &Previous) {
        let value = match self.mode {
            PointMode::Linear => on_line(point, previous, rows.end).unwrap_or(point.value),
            PointMode::Hold => point.value,
            PointMode::Total => {
                let share = total_in(&point.stored, point.value, rows.start, rows.end);
                if !point.given {
                    let width = (point.end() - point.start()) as f64;
                    self.left = point.value * (point.end() - rows.end) as f64 / width;
                } else if share.is_finite() {
                    self.left -= share;
                }
                share
            }
        };
        self.add(rows, point, value, rows.has_end_of(point));
    }

    fn nothing(&mut self, _: &mut Rows, _: &Point) {}

    fn carry(&mut self, rows: &mut Rows, point: &Point) {
        let total = self.mode == PointMode::Total;
        let rest = match point.given {
            false => point.value,
            true if total => self.left,
            // the row before had its value already
            true if point.tier != 0 => return,
            // there is no later sample that a line could go to
            true if point.end() >= self.newest => point.value,
            true => {
                if point.value.is_finite() {
                    rows.add_evidence(point, true);
                }
                return;
            }
        };
        self.add(rows, point, rest, true);
    }

    fn close(&mut self, rows: &mut Rows) {
        if std::mem::take(&mut self.nonzero) {
            rows.mark_nonzero();
        }
        rows.close(self.aggregator.flush());
    }
}

/// Gives the seconds of a row, each once, with the value that was stored for them or as a gap.
pub(super) struct Conditions<'a> {
    aggregator: &'a mut Aggregator,
    mode: PointMode,
    anomaly_bit: bool,
    wants_gaps: bool,
    /// A single row starts no earlier than the window.
    earliest: Seconds,
    /// The seconds from the start of the row that were given.
    covered: Seconds,
    gap: Gap,
}

/// Missing time that is not given yet, so that what follows it can be joined.
#[derive(Clone, Copy, Default)]
struct Gap {
    duration: Seconds,
    cadence: Seconds,
    /// The seconds of it that no stored gap stands for. They count as many samples as fit in all of them.
    inferred: Seconds,
    /// The samples of the others. Each stored gap counts for itself.
    samples: usize,
    first: bool,
}

fn samples_in(duration: Seconds, cadence: Seconds) -> usize {
    usize::try_from(duration / cadence.max(1)).unwrap_or(0)
}

impl<'a> Conditions<'a> {
    pub fn new(settings: &Settings, aggregator: &'a mut Aggregator) -> Self {
        let window = &settings.window;
        Self {
            mode: settings.mode,
            anomaly_bit: settings.anomaly_bit,
            wants_gaps: aggregator.wants_gaps(),
            aggregator,
            earliest: if window.points == 1 {
                window.after
            } else {
                Seconds::MIN
            },
            covered: 0,
            gap: Gap::default(),
        }
    }

    /// Where the seconds start that the row did not get yet.
    fn uncovered(&self, rows: &Rows) -> Seconds {
        rows.start.max(self.earliest) + self.covered
    }

    /// Gives the seconds of the point that are in the row and that it did not get yet.
    #[inline]
    fn give(&mut self, rows: &mut Rows, point: &Point, value: f64) {
        let uncovered = self.uncovered(rows);
        let from = point.start().max(uncovered);
        if from > uncovered && self.wants_gaps {
            self.add_inferred_gap(from - uncovered, point.cadence);
            self.covered += from - uncovered;
        }
        let duration = (point.end().min(rows.end) - from).max(0);
        self.covered += duration;

        if value.is_finite() {
            self.flush_gap();
            let stored = &point.stored;
            self.aggregator.add_point(&GroupPoint {
                value,
                sum: stored.sum,
                min: stored.min,
                max: stored.max,
                // more than one compares the value with min and max, which the anomaly rate is not in
                count: if self.anomaly_bit {
                    1
                } else {
                    stored.count as usize
                },
                duration,
                samples: 1,
                is_gap: false,
                first: !point.given,
            });
            rows.count(point, value, rows.has_end_of(point));
        } else if point.missing && point.start() > 0 {
            self.add_missing(from, duration, point);
        } else {
            self.add_stored_gap(duration, point.cadence, !point.given);
        }
    }

    /// Time after the last point: gaps where its next ones were due, although a row may start between two.
    fn add_missing(&mut self, from: Seconds, duration: Seconds, point: &Point) {
        let cadence = point.cadence;
        let into_one = (from - point.start()) % cadence.max(1);
        let rest_of_one = if into_one == 0 {
            0
        } else {
            duration.min(cadence - into_one)
        };
        // the row before had the start of that one
        self.add_stored_gap(rest_of_one, cadence, false);
        self.add_stored_gap(duration - rest_of_one, cadence, true);
    }

    fn add_stored_gap(&mut self, duration: Seconds, cadence: Seconds, first: bool) {
        if self.extend_gap(duration, cadence, first) {
            self.gap.samples += samples_in(duration + cadence - 1, cadence);
        }
    }

    fn add_inferred_gap(&mut self, duration: Seconds, cadence: Seconds) {
        if self.extend_gap(duration, cadence, true) {
            self.gap.inferred += duration;
        }
    }

    fn extend_gap(&mut self, duration: Seconds, cadence: Seconds, first: bool) -> bool {
        if !self.wants_gaps || duration <= 0 {
            return false;
        }
        if (self.gap.cadence, self.gap.first) != (cadence, first) {
            self.flush_gap();
        }
        self.gap.duration += duration;
        (self.gap.cadence, self.gap.first) = (cadence, first);
        true
    }

    fn flush_gap(&mut self) {
        if self.gap.duration > 0 {
            let gap = std::mem::take(&mut self.gap);
            let samples = gap.samples + samples_in(gap.inferred, gap.cadence);
            let point = GroupPoint::gap(gap.duration, samples.max(1), gap.first);
            self.aggregator.add_point(&point);
        }
    }
}

impl Give for Conditions<'_> {
    fn wants_gaps(&self) -> bool {
        self.wants_gaps
    }

    fn whole(&mut self, rows: &mut Rows, point: &Point) {
        self.give(rows, point, point.value);
    }

    fn share(&mut self, rows: &mut Rows, point: &Point, previous: &Previous) {
        let line = match self.mode {
            PointMode::Linear => on_line(point, previous, rows.end),
            PointMode::Hold | PointMode::Total => None,
        };
        self.give(rows, point, line.unwrap_or(point.value));
    }

    fn nothing(&mut self, rows: &mut Rows, next: &Point) {
        self.add_inferred_gap(rows.end - self.uncovered(rows), next.cadence);
    }

    fn carry(&mut self, rows: &mut Rows, point: &Point) {
        self.give(rows, point, point.value);
    }

    fn close(&mut self, rows: &mut Rows) {
        self.flush_gap();
        self.covered = 0;
        let value = self.aggregator.flush();
        // the answer to the question decides, not the data
        if value.is_some_and(|value| value != 0.0) {
            rows.mark_nonzero();
        }
        rows.close(value);
    }
}
