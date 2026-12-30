// SPDX-License-Identifier: GPL-3.0-or-later
//! One metric: read the planned tiers and make one value per row. C: `query-execute.c`.
//!
//! # Words
//!
//! - **Row**: one line of the answer, the seconds after `start` up to and including `end`. All rows have the same width.
//! - **Point**: what the storage returns for the seconds after `start_time` up to and including `end_time`. At tier 0
//!   it is one collected sample, above it many. It can be narrower or wider than a row.
//! - **Cadence**: the seconds from one stored point to the next, which is the width that a point was stored with.
//! - **Part**: an entry of the plan, a time that one tier answers. Coarse tiers come first, finer ones after them.
//! - **Given**: a row has had the point, or some of it. The totals of the metric count a point when it is first given.
//! - **Carried**: what is left of a point after the last row that it closed. It goes to the next row.
//! - **Evidence**: the anomalies and resets behind a value. A sample of tier 0 is evidence only for the row in which it
//!   ends; a point of a higher tier for every row that gets something of it, but its reset only for the last.
//!
//! # A point over two rows
//!
//! ```text
//! rows      |--------- A ---------|--------- B ---------|
//! points    |--- 1 ---|------- 2 -------|------ 3 ------|
//! ```
//!
//! Point 1 ends inside row A, which gets it *whole*. Point 2 is the first one that does not end inside of A: it closes
//! the row with a *share*, and is then *carried* to B. What share and carried part are depends on the time grouping:
//!
//! | | share of A | carried to B |
//! |---|---|---|
//! | a sum | the seconds in A | the seconds in B |
//! | other values | the value at the end of A, on the line from 1 to 2 | nothing, as 3 has a line from 2; all if A had none |
//! | a condition | the seconds in A, with that value | the seconds in B, with the value of 2 |
//!
//! A point can close many rows, if it is wider than they are. Without a point a row gets *nothing* and is empty.
//!
//! # Where tiers meet
//!
//! ```text
//! rows      |------ A ------|------ B ------|------ C ------|
//! tier 1    |---------- 1 ----------|---------- 2 ----------|
//! tier 0                          |-3-|-4-|-5-|-6-|-7-|-8-|-9-|
//! ```
//!
//! An average of points of both tiers would be mostly that of tier 0, which has many for the same time. So a row takes one
//! tier: [`Plan::by_rows`] moves the end of a part to that of a row, before anything is read. Each part is a **segment**
//! of rows that is read by itself, and its rows are what they would be if there were no other tier. Here B is in both
//! tiers, and goes to the one that has most of it.
//!
//! A row can get points of both only if their number does not matter to its answer ([`joins_tiers`]): a sum, a share of
//! the time, a largest value. These lose nothing in rows of any width, so all parts are one segment. The first point
//! that reaches the end of its part is the last one of tier 1, here 2. The first of tier 0, here 3, is read together with
//! it. Each second is used once, and the finer tier wins: 2 is cut where 3 starts, and not used if 3 starts with it.
//!
//! # Who decides what
//!
//! - [`Plan`]: which tier answers which rows.
//! - [`Points`]: which stored points a segment has, in which order, and what one is worth. Nearly all need no thought:
//!   they lie in one row, one after another. These it gives as a [`Run`](points::Run), a piece of what the storage
//!   returned, and the others as a [`Point`](points::Point), one at a time.
//! - [`fill`]: which rows a point reaches, and whether they get it whole, a share or the rest.
//! - [`Give`]: what that is, by [`Values`] or, where the time grouping asks a question about the data, by [`Conditions`].
//! - [`Rows`]: what else a row says: nonzero, reset, anomaly rate.

mod give;
mod points;
mod rows;
#[cfg(test)]
mod tests;

use nd_base::{STORAGE_TIERS, Seconds, StoragePoint};
use nd_storage::Priority;
use nd_timegroup::{Aggregator, PointMode, TierFetch, TimeGrouping};

use crate::flags::{DimFlags, Options, ValueFlags};
use crate::plan::{self, Plan, PlanEntry, Tiers};
use crate::request::QueryError;
use crate::stats::Stats;
use crate::window::Window;
use give::{Conditions, Give, Values};
use points::{BATCH, Points, Source, Stream};
use rows::{Previous, Rows};

/// How every metric of a query is read.
#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub window: Window,
    pub grouping: TimeGrouping,
    fetch: TierFetch,
    mode: PointMode,
    pub absolute: bool,
    anomaly_bit: bool,
    pub forced_tier: Option<usize>,
    pub priority: Priority,
    /// A row can have points of more than one tier: all parts of the plan are one segment.
    joins_tiers: bool,
    /// `latest` can answer one row from the collector.
    latest_from_collector: bool,
}

impl Settings {
    pub fn new(
        window: Window,
        grouping: TimeGrouping,
        options: Options,
        forced_tier: Option<usize>,
        priority: Priority,
        resampling: Seconds,
    ) -> Self {
        let anomaly_bit = options.contains(Options::ANOMALY_BIT);
        Self {
            window,
            grouping,
            fetch: grouping.traits().fetch,
            mode: if anomaly_bit {
                PointMode::Hold
            } else {
                grouping.traits().mode
            },
            absolute: options.contains(Options::ABSOLUTE),
            anomaly_bit,
            forced_tier,
            priority,
            joins_tiers: joins_tiers(grouping, anomaly_bit),
            latest_from_collector: grouping == TimeGrouping::Latest
                && window.points == 1
                && resampling <= 0
                && forced_tier.is_none()
                && !anomaly_bit,
        }
    }
}

fn joins_tiers(grouping: TimeGrouping, anomaly_bit: bool) -> bool {
    let traits = grouping.traits();
    // the sum of anomaly rates is one of points, not of seconds
    traits.joins_tiers && !(anomaly_bit && traits.mode == PointMode::Total)
}

/// Batches kept from one metric to the next.
#[derive(Default)]
pub(crate) struct Buffers(Vec<Box<[StoragePoint; BATCH]>>);

/// A metric that is ready to run: its cursors are open, so the engines can load ahead.
// kept in a short queue on the stack; boxing the cursors would cost an allocation for every metric
#[allow(clippy::large_enum_variant)]
pub(crate) enum Prepared<'t, 'a> {
    /// Nothing covers the window.
    NoData,
    Latest {
        value: f64,
    },
    Read {
        plan: Plan,
        streams: [Option<Stream>; STORAGE_TIERS],
        tiers: &'t Tiers<'a>,
        stored_as_rate: bool,
    },
}

pub(crate) fn prepare<'t, 'a>(
    settings: &Settings,
    tiers: &'t Tiers<'a>,
    stored_as_rate: bool,
    last_value: Option<f64>,
    buffers: &mut Buffers,
) -> Prepared<'t, 'a> {
    let window = &settings.window;
    if settings.latest_from_collector
        && let Some(value) = last_value.filter(|v| v.is_finite())
        && let Some(tier0) = tiers[0]
        && let Some(kept) = tier0.kept
        && kept.last <= window.before
        && kept.last.saturating_add(tier0.update_every) >= window.after
    {
        return Prepared::Latest { value };
    }

    let Some(plan) = plan::build(
        tiers,
        settings.forced_tier,
        window.after,
        window.before,
        window.points,
    ) else {
        return Prepared::NoData;
    };
    let plan = if settings.joins_tiers {
        plan
    } else {
        plan.by_rows(tiers, window)
    };

    let mut streams: [Option<Stream>; STORAGE_TIERS] = Default::default();
    for (i, (entry, slot)) in plan.entries().iter().zip(&mut streams).enumerate() {
        let (Some((after, before)), Some(tier)) = (
            plan.expanded(i, tiers),
            tiers.get(entry.tier).copied().flatten(),
        ) else {
            return Prepared::NoData;
        };
        let buffer = buffers
            .0
            .pop()
            .unwrap_or_else(|| Box::new([StoragePoint::UNSET; BATCH]));
        let cursor = tier.metric.query(after, before, settings.priority);
        *slot = Some(Stream::new(cursor, buffer, settings.absolute));
    }
    Prepared::Read {
        plan,
        streams,
        tiers,
        stored_as_rate,
    }
}

/// One metric's answer. It is reused between metrics.
#[derive(Default)]
pub(crate) struct Samples {
    pub values: Vec<f64>,
    pub anomaly: Vec<f64>,
    pub flags: Vec<ValueFlags>,
    /// Gained while running: queried, nonzero or failed.
    pub status: DimFlags,
    /// Each stored point once.
    pub stats: Stats,
    pub min: f64,
    pub max: f64,
    pub queries: [u64; STORAGE_TIERS],
    pub points_read: [u64; STORAGE_TIERS],
    pub plan: Plan,
    /// What each row got, to explain it.
    #[cfg(test)]
    got: Vec<tests::Got>,
}

impl Samples {
    fn clear(&mut self) {
        self.values.clear();
        self.anomaly.clear();
        self.flags.clear();
        self.status = DimFlags::empty();
        self.stats = Stats::default();
        (self.min, self.max) = (f64::NAN, f64::NAN);
        self.queries = [0; STORAGE_TIERS];
        self.points_read = [0; STORAGE_TIERS];
        self.plan = Plan::default();
        #[cfg(test)]
        self.got.clear();
    }

    fn push(&mut self, value: f64, anomaly: f64, flags: ValueFlags) {
        if self.values.is_empty() {
            (self.min, self.max) = (value, value);
        } else {
            if value < self.min {
                self.min = value;
            }
            if value > self.max {
                self.max = value;
            }
        }
        self.values.push(value);
        self.anomaly.push(anomaly);
        self.flags.push(flags);
    }

    /// The rows after the last one that was made.
    fn fill_empty(&mut self, rows: usize) {
        self.values.resize(rows, 0.0);
        self.anomaly.resize(rows, 0.0);
        self.flags.resize(rows, ValueFlags::EMPTY);
    }

    fn latest(&mut self, value: f64) {
        self.status = DimFlags::QUERIED;
        if value != 0.0 {
            self.status |= DimFlags::NONZERO;
        }
        self.stats = Stats {
            min: value,
            max: value,
            sum: value,
            count: 1,
            anomaly_count: 0,
        };
        self.push(value, 0.0, ValueFlags::empty());
    }
}

/// Asks now and then whether to give up.
struct Stop<'a> {
    ask: &'a dyn Fn() -> Result<(), QueryError>,
    steps: usize,
}

impl Stop<'_> {
    #[inline]
    fn step(&mut self, steps: usize) -> Result<(), QueryError> {
        self.steps += steps;
        if self.steps >= 4096 {
            self.steps = 0;
            (self.ask)()?;
        }
        Ok(())
    }
}

/// Runs a prepared metric into `samples`. `stop` is asked now and then whether to give up.
pub(crate) fn run(
    settings: &Settings,
    prepared: Prepared,
    aggregator: &mut Aggregator,
    samples: &mut Samples,
    buffers: &mut Buffers,
    stop: &dyn Fn() -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    samples.clear();
    aggregator.reset();
    let (plan, mut streams, tiers, stored_as_rate) = match prepared {
        Prepared::NoData => {
            samples.status = DimFlags::FAILED;
            return Ok(());
        }
        Prepared::Latest { value } => {
            samples.latest(if settings.absolute {
                value.abs()
            } else {
                value
            });
            return Ok(());
        }
        Prepared::Read {
            plan,
            streams,
            tiers,
            stored_as_rate,
        } => (plan, streams, tiers, stored_as_rate),
    };

    samples.status = DimFlags::QUERIED;
    samples.plan = plan;
    for entry in plan.entries() {
        if let Some(queries) = samples.queries.get_mut(entry.tier) {
            *queries += 1;
        }
    }
    // each row adds a point: room for all at once, not in steps
    let count = settings.window.points;
    samples.values.reserve_exact(count);
    samples.anomaly.reserve_exact(count);
    samples.flags.reserve_exact(count);

    let mut rows = Rows::new(&settings.window, samples);
    let stop = Stop {
        ask: stop,
        steps: 0,
    };
    let source = Source {
        settings,
        tiers,
        stored_as_rate,
    };
    let parts = plan.entries();
    if settings.grouping.is_condition() {
        let give = Conditions::new(settings, aggregator);
        read(source, parts, &mut streams, give, &mut rows, stop)?;
    } else {
        let newest = tiers[0]
            .and_then(|tier| tier.kept)
            .map_or(0, |kept| kept.last);
        let give = Values::new(settings, aggregator, newest);
        read(source, parts, &mut streams, give, &mut rows, stop)?;
    }
    samples.fill_empty(settings.window.points);
    // the cursors stay open until here, so that all buffers come back
    for (part, stream) in parts.iter().zip(streams.into_iter().flatten()) {
        if let Some(read) = samples.points_read.get_mut(part.tier) {
            *read += stream.read;
        }
        buffers.0.push(stream.into_buffer());
    }
    Ok(())
}

/// Fills all rows, one segment after another.
fn read(
    source: Source,
    parts: &[PlanEntry],
    streams: &mut [Option<Stream>],
    mut give: impl Give,
    rows: &mut Rows,
    mut stop: Stop,
) -> Result<(), QueryError> {
    let window = &source.settings.window;
    let size = if source.settings.joins_tiers {
        parts.len().max(1)
    } else {
        1
    };
    let mut segments = parts.chunks(size).zip(streams.chunks_mut(size)).peekable();
    let mut starts = Seconds::MIN;
    while let Some((parts, streams)) = segments.next() {
        let more = segments.peek().is_some();
        rows.until = match parts.last() {
            Some(part) if more => part.before,
            _ => window.row_time(window.points - 1),
        };
        let mut points = Points::new(source, parts, streams, starts);
        fill(&mut points, &mut give, rows, more, &mut stop)?;
        starts = rows.start;
    }
    Ok(())
}

/// Which rows of a segment each point reaches, in time order. `all`: also the rows long after the last point.
fn fill(
    points: &mut Points,
    give: &mut impl Give,
    rows: &mut Rows,
    all: bool,
    stop: &mut Stop,
) -> Result<(), QueryError> {
    let mut previous = Previous::NONE;
    while !rows.are_done() && (all || give.wants_gaps() || !points.are_over()) {
        points.start_row(rows.end);
        // those that end inside the row belong to it alone
        let mut point = loop {
            if let Some(run) = points.next_whole() {
                stop.step(run.stored.len())?;
                let (inside, last) = run.split_end(rows.end);
                if let Some(last) = inside.as_previous() {
                    give.run(rows, &inside);
                    previous = last;
                }
                match last {
                    Some(last) => break run.point(last),
                    None => continue,
                }
            }
            stop.step(1)?;
            let mut point = points.next();
            if point.end() >= rows.end {
                break point;
            }
            if point.end() > rows.start {
                if point.given {
                    give.carry(rows, &point);
                } else {
                    give.whole(rows, &point);
                }
                point.given = true;
            }
            previous = Previous::of(&point);
        };
        // the next one closes this row, and those after it that it reaches the end of
        while rows.end <= point.end() && !rows.are_done() {
            stop.step(1)?;
            if point.start() < rows.end {
                give.share(rows, &point, &previous);
                point.given = true;
            } else {
                give.nothing(rows, &point);
            }
            give.close(rows);
        }
        if point.end() > rows.start && !rows.are_done() {
            give.carry(rows, &point);
        }
        previous = Previous::of(&point);
    }
    Ok(())
}
