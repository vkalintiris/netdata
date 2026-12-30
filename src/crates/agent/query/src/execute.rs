// SPDX-License-Identifier: GPL-3.0-or-later
//! One metric: read the planned tiers and make one value per row. C: `query-execute.c`.

use nd_base::{STORAGE_TIERS, Seconds, SnFlags, StoragePoint};
use nd_storage::{Cursor, Priority};
use nd_timegroup::{Aggregator, Point as GroupPoint, PointMode, TierFetch, TimeGrouping};

use crate::flags::{DimFlags, Options, ValueFlags};
use crate::plan::{self, Plan, Tiers};
use crate::request::QueryError;
use crate::stats::Stats;
use crate::window::Window;

const BATCH: usize = 64;

/// How every metric of a query is read.
#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub window: Window,
    pub grouping: TimeGrouping,
    fetch: TierFetch,
    mode: PointMode,
    pub absolute: bool,
    anomaly_bit: bool,
    forced_tier: Option<usize>,
    pub priority: Priority,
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
            fetch: grouping.tier_fetch(),
            mode: if anomaly_bit {
                PointMode::Hold
            } else {
                grouping.point_mode()
            },
            absolute: options.contains(Options::ABSOLUTE),
            anomaly_bit,
            forced_tier,
            priority,
            latest_from_collector: grouping == TimeGrouping::Latest
                && window.points == 1
                && resampling <= 0
                && forced_tier.is_none()
                && !anomaly_bit,
        }
    }
}

/// The points of one plan entry.
pub(crate) struct Stream {
    cursor: Box<dyn Cursor>,
    points: Box<[StoragePoint; BATCH]>,
    len: usize,
    at: usize,
}

impl Stream {
    fn next(&mut self) -> Option<StoragePoint> {
        if self.at == self.len {
            self.len = self.cursor.next_batch(&mut self.points[..]);
            self.at = 0;
        }
        if self.at >= self.len {
            return None;
        }
        let point = self.points.get(self.at).copied();
        self.at += 1;
        point
    }
}

/// Batches kept from one metric to the next.
#[derive(Default)]
pub(crate) struct Buffers(Vec<Box<[StoragePoint; BATCH]>>);

/// A metric that is ready to run: its cursors are open, so the engines can load ahead.
// kept in a short queue on the stack; boxing the cursors would cost an allocation for every metric
#[allow(clippy::large_enum_variant)]
pub(crate) enum Prepared {
    /// Nothing covers the window.
    NoData,
    Latest {
        value: f64,
    },
    Read {
        plan: Plan,
        streams: [Option<Stream>; STORAGE_TIERS],
    },
}

pub(crate) fn prepare(
    settings: &Settings,
    tiers: &Tiers,
    last_value: Option<f64>,
    buffers: &mut Buffers,
) -> Prepared {
    let window = &settings.window;
    if settings.latest_from_collector
        && let Some(value) = last_value.filter(|v| v.is_finite())
        && let Some(tier0) = tiers[0]
        && tier0.last <= window.before
        && tier0.last.saturating_add(tier0.update_every) >= window.after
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

    let mut streams: [Option<Stream>; STORAGE_TIERS] = Default::default();
    for (i, (entry, slot)) in plan.entries().iter().zip(&mut streams).enumerate() {
        let (Some((after, before)), Some(tier)) = (
            plan.expanded(i, tiers),
            tiers.get(entry.tier).copied().flatten(),
        ) else {
            return Prepared::NoData;
        };
        *slot = Some(Stream {
            cursor: tier.metric.query(after, before, settings.priority),
            points: buffers
                .0
                .pop()
                .unwrap_or_else(|| Box::new([StoragePoint::UNSET; BATCH])),
            len: 0,
            at: 0,
        });
    }
    Prepared::Read { plan, streams }
}

/// One metric's answer. It is reused between metrics.
#[derive(Default)]
pub(crate) struct Column {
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
}

impl Column {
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
}

#[derive(Clone, Copy)]
struct ReadPoint {
    sp: StoragePoint,
    value: f64,
    /// The width of the stored point, before projection clips it.
    cadence: Seconds,
    tier: usize,
    /// Its totals are counted.
    added: bool,
    /// Not a stored point.
    synthetic: bool,
}

impl ReadPoint {
    const EMPTY: Self = Self {
        sp: StoragePoint::UNSET,
        value: f64::NAN,
        cadence: 0,
        tier: 0,
        added: false,
        synthetic: true,
    };

    /// Moves the point to the row that ends at `now`.
    fn project(&mut self, previous: &Self, now: Seconds, row: Seconds, mode: PointMode) {
        match mode {
            PointMode::Linear => {
                let width = self.sp.end_time - self.sp.start_time;
                if width > 1
                    && previous.sp.end_time == self.sp.start_time
                    && self.value.is_finite()
                    && previous.value.is_finite()
                {
                    self.value = previous.value
                        + (self.value - previous.value)
                            * (1.0 - (self.sp.end_time - now) as f64 / width as f64);
                    self.sp.end_time = now;
                }
            }
            PointMode::Total => self.value = self.total_in(now - row, now),
            PointMode::Hold => {}
        }
    }

    /// The part of a total that falls between `start` and `end`.
    fn total_in(&self, start: Seconds, end: Seconds) -> f64 {
        let duration = self.sp.end_time - self.sp.start_time;
        if duration <= 0 {
            return self.value;
        }
        let from = self.sp.start_time.max(start);
        let to = self.sp.end_time.min(end);
        if to <= from {
            f64::NAN
        } else if from == self.sp.start_time && to == self.sp.end_time {
            self.value
        } else {
            self.value * (to - from) as f64 / duration as f64
        }
    }
}

/// Where the read is in the plan.
struct Cursors<'t, 'a> {
    plan: Plan,
    streams: [Option<Stream>; STORAGE_TIERS],
    tiers: &'t Tiers<'a>,
    current: usize,
    /// A stored point ending here or later moves to the next entry.
    expires: Seconds,
    /// The same for rows; `None` never.
    row_expires: Option<Seconds>,
    row_offset: Seconds,
    end: Seconds,
}

impl Cursors<'_, '_> {
    fn expire_at(&mut self, at: Seconds) {
        self.expires = at;
        self.row_expires = at.checked_add(self.row_offset);
    }

    fn activate(&mut self, i: usize) {
        self.current = i;
        let entries = self.plan.entries();
        if let Some(entry) = entries.get(i) {
            let at = match entries.get(i + 1) {
                Some(next) if next.after < entry.before => next.after,
                _ => entry.before,
            };
            self.expire_at(at);
        }
    }

    fn advance(&mut self, now: Seconds, last_end: Seconds) -> bool {
        let entries = self.plan.entries();
        let next = entries
            .iter()
            .enumerate()
            .skip(self.current + 1)
            .find(|(_, e)| now < e.before && last_end < e.before)
            .map(|(i, _)| i);
        match next {
            Some(next) => {
                // the old cursor stays open until the metric ends, so that its buffer is reused
                self.activate(next);
                true
            }
            None => {
                self.expire_at(self.end);
                false
            }
        }
    }

    fn has_next_entry(&self) -> bool {
        self.current + 1 < self.plan.entries().len()
    }

    fn tier(&self) -> usize {
        self.plan.entries().get(self.current).map_or(0, |e| e.tier)
    }

    fn tier_interval(&self, tier: usize) -> Seconds {
        self.tiers
            .get(tier)
            .copied()
            .flatten()
            .map_or(0, |d| d.update_every)
    }

    fn next(&mut self) -> Option<StoragePoint> {
        self.streams.get_mut(self.current)?.as_mut()?.next()
    }

    /// True when the current entry has no more points.
    fn finished(&mut self) -> bool {
        let Some(Some(stream)) = self.streams.get_mut(self.current) else {
            return true;
        };
        match stream.next() {
            Some(_) => {
                stream.at -= 1;
                false
            }
            None => true,
        }
    }
}

/// Missing time not yet given to the time grouping.
#[derive(Clone, Copy, Default)]
struct PendingGap {
    duration: Seconds,
    cadence: Seconds,
    inferred: Seconds,
    samples: usize,
    first: bool,
}

impl PendingGap {
    fn flush(&mut self, aggregator: &mut Aggregator) {
        if self.duration <= 0 {
            return;
        }
        let samples = self.samples + usize::try_from(self.inferred / self.cadence).unwrap_or(0);
        aggregator.add_point(&GroupPoint::gap(self.duration, samples.max(1), self.first));
        *self = Self::default();
    }
}

/// What the current row has collected.
#[derive(Clone, Copy, Default)]
struct Row {
    end: Seconds,
    nonzero: bool,
    /// Seconds of the row already accounted for, for the condition groupings.
    covered: Seconds,
    count: u64,
    anomaly_count: u64,
    reset: bool,
    gap: PendingGap,
}

impl Row {
    fn evidence(&mut self, sp: &StoragePoint) {
        if self.count == 0 || (sp.count != 0 && sp.sum.is_finite()) {
            self.count += u64::from(sp.count);
            self.anomaly_count += u64::from(sp.anomaly_count);
        }
    }
}

struct Run<'t, 'a, 'g> {
    settings: &'t Settings,
    cursors: Cursors<'t, 'a>,
    aggregator: &'g mut Aggregator,
    condition: bool,
    wants_gaps: bool,
    row: Row,
    /// Each stored point once.
    total: Stats,
}

impl Run<'_, '_, '_> {
    fn count_once(&mut self, point: &ReadPoint) {
        if !point.added {
            self.total.merge(&Stats::of(&point.sp));
        }
    }

    /// Where the row starts. A single row is clipped to the window.
    fn row_start(&self) -> Seconds {
        let window = &self.settings.window;
        let start = self.row.end - window.update_every;
        if window.points == 1 {
            start.max(window.after)
        } else {
            start
        }
    }

    fn add_gap(&mut self, duration: Seconds, cadence: Seconds, first: bool, inferred: bool) {
        if !self.wants_gaps || duration <= 0 {
            return;
        }
        let cadence = [
            cadence,
            self.cursors.tier_interval(self.cursors.tier()),
            self.settings.window.granularity,
        ]
        .into_iter()
        .find(|&c| c > 0)
        .unwrap_or(1);
        let gap = &mut self.row.gap;
        if gap.duration > 0 && (gap.cadence != cadence || gap.first != first) {
            gap.flush(self.aggregator);
        }
        gap.duration += duration;
        gap.cadence = cadence;
        // inferred bridges count elapsed slots; delivered gaps keep their own weights
        if inferred {
            gap.inferred += duration;
        } else {
            gap.samples += usize::try_from((duration + cadence - 1) / cadence).unwrap_or(0);
        }
        gap.first = first;
    }

    /// A gap on the grid of the stored slots; a row may start inside a slot the previous one had.
    fn add_synthetic_gap(
        &mut self,
        mut from: Seconds,
        to: Seconds,
        origin: Seconds,
        cadence: Seconds,
    ) {
        let offset = (from - origin) % cadence;
        if offset != 0 {
            let duration = (to - from).min(cadence - offset);
            self.add_gap(duration, cadence, false, false);
            from += duration;
        }
        self.add_gap(to - from, cadence, true, false);
    }

    /// Gives one delivery of a point to the current row. `source_end` is where the stored point ends; `evidence`
    /// says that its flags and anomaly rate count for this row.
    fn add(
        &mut self,
        point: &ReadPoint,
        gap_cadence: Seconds,
        source_end: Seconds,
        evidence: bool,
    ) {
        let in_row = source_end > self.row.end - self.settings.window.update_every
            && source_end <= self.row.end;
        let reset = point.sp.flags.contains(SnFlags::RESET) && in_row;

        if !self.condition {
            if point.value.is_finite() {
                self.row.nonzero |= point.value != 0.0;
                self.row.reset |= reset;
                self.aggregator.add(point.value);
                if point.tier != 0 || in_row {
                    self.row.evidence(&point.sp);
                }
                self.count_once(point);
            }
            return;
        }

        // The time a point stands for is its overlap with what the row has not accounted for yet: a point wider
        // than the row is delivered again with its original start.
        let slot = self.row_start() + self.row.covered;
        let cadence = if point.cadence > 0 {
            point.cadence
        } else {
            gap_cadence
        };
        let empty = point.sp.end_time <= point.sp.start_time;
        let (from, to) = if empty {
            (slot, self.row.end)
        } else {
            (
                point.sp.start_time.max(slot),
                point.sp.end_time.min(self.row.end),
            )
        };
        if from > slot && self.wants_gaps {
            self.add_gap(from - slot, cadence, true, true);
            self.row.covered += from - slot;
        }
        let duration = (to - from).max(0);
        self.row.covered += duration;

        if point.value.is_finite() {
            self.row.gap.flush(self.aggregator);
            self.row.nonzero |= point.value != 0.0;
            self.row.reset |= evidence && reset;
            // the window model compares the value with min and max, which the anomaly rate is not in
            let count = if self.settings.anomaly_bit {
                1
            } else {
                point.sp.count as usize
            };
            self.aggregator.add_point(&GroupPoint {
                value: point.value,
                sum: point.sp.sum,
                min: point.sp.min,
                max: point.sp.max,
                count,
                duration,
                samples: 1,
                is_gap: false,
                first: !point.added,
            });
            if evidence && (point.tier != 0 || in_row) {
                self.row.evidence(&point.sp);
            }
            self.count_once(point);
        } else if self.wants_gaps && duration > 0 {
            if point.synthetic && point.cadence > 0 && point.sp.start_time > 0 {
                self.add_synthetic_gap(from, to, point.sp.start_time, cadence);
            } else {
                self.add_gap(duration, cadence, !point.added, empty);
            }
        }
    }

    fn end_row(&mut self, column: &mut Column) {
        self.row.gap.flush(self.aggregator);
        if self.row.nonzero && !self.condition {
            column.status |= DimFlags::NONZERO;
        }
        let mut flags = if self.row.reset {
            ValueFlags::RESET
        } else {
            ValueFlags::empty()
        };
        let value = self.aggregator.flush().unwrap_or_else(|| {
            flags |= ValueFlags::EMPTY;
            0.0
        });
        // a condition answers a question about the data, so the answer decides what is zero
        if self.condition && value != 0.0 {
            column.status |= DimFlags::NONZERO;
        }
        let anomaly = if self.row.count == 0 {
            0.0
        } else {
            self.row.anomaly_count as f64 * 100.0 / self.row.count as f64
        };
        column.push(value, anomaly, flags);
        self.row = Row {
            end: self.row.end,
            ..Row::default()
        };
    }

    fn value_of(
        &self,
        sp: &StoragePoint,
        stored_as_rate: bool,
        prepared_sum: f64,
        row_start: Seconds,
    ) -> f64 {
        if sp.count == 0 || !sp.sum.is_finite() {
            return f64::NAN;
        }
        if self.settings.anomaly_bit {
            return f64::from(sp.anomaly_count) * 100.0 / f64::from(sp.count);
        }
        match self.settings.fetch {
            TierFetch::Average => sp.sum / f64::from(sp.count),
            TierFetch::Min => sp.min,
            TierFetch::Max => sp.max,
            TierFetch::Sum => {
                let mut value = prepared_sum;
                // the sum of rates over their time is a volume
                if stored_as_rate {
                    let duration = sp.end_time - sp.start_time;
                    if duration > 0 {
                        value *= duration as f64 / f64::from(sp.count);
                    }
                }
                if sp.start_time < row_start && sp.end_time < self.row.end {
                    let point = ReadPoint {
                        sp: *sp,
                        value,
                        ..ReadPoint::EMPTY
                    };
                    value = point.total_in(row_start, self.row.end);
                }
                value
            }
        }
    }
}

fn make_positive(sp: &mut StoragePoint) {
    if sp.count != 0 && sp.sum.is_finite() {
        (sp.sum, sp.min, sp.max) = (sp.sum.abs(), sp.min.abs(), sp.max.abs());
        if sp.min > sp.max {
            std::mem::swap(&mut sp.min, &mut sp.max);
        }
    }
}

/// Runs a prepared metric into `column`. `stop` is asked now and then whether to give up.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run(
    settings: &Settings,
    prepared: Prepared,
    tiers: &Tiers,
    stored_as_rate: bool,
    aggregator: &mut Aggregator,
    column: &mut Column,
    buffers: &mut Buffers,
    stop: &dyn Fn() -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    let window = settings.window;
    column.clear();
    aggregator.reset();

    let (plan, streams) = match prepared {
        Prepared::NoData => {
            column.status = DimFlags::FAILED;
            return Ok(());
        }
        Prepared::Latest { value } => {
            let value = if settings.absolute {
                value.abs()
            } else {
                value
            };
            column.status = DimFlags::QUERIED;
            if value != 0.0 {
                column.status |= DimFlags::NONZERO;
            }
            column.stats = Stats {
                min: value,
                max: value,
                sum: value,
                count: 1,
                anomaly_count: 0,
            };
            column.push(value, 0.0, ValueFlags::empty());
            return Ok(());
        }
        Prepared::Read { plan, streams } => (plan, streams),
    };

    column.status = DimFlags::QUERIED;
    column.plan = plan;
    // each row adds a point: room for all at once, not in steps
    column.values.reserve_exact(window.points);
    column.anomaly.reserve_exact(window.points);
    column.flags.reserve_exact(window.points);
    for entry in plan.entries() {
        if let Some(queries) = column.queries.get_mut(entry.tier) {
            *queries += 1;
        }
    }

    let total_mode = settings.mode == PointMode::Total;
    let mut cursors = Cursors {
        plan,
        streams,
        tiers,
        current: 0,
        expires: 0,
        row_expires: None,
        row_offset: if total_mode { window.update_every } else { 0 },
        end: window.before,
    };
    cursors.activate(0);

    let condition = settings.grouping.is_condition();
    let mut run = Run {
        settings,
        cursors,
        wants_gaps: aggregator.wants_gaps(),
        aggregator,
        condition,
        row: Row::default(),
        total: Stats::default(),
    };

    let mut last2 = ReadPoint::EMPTY;
    let mut last1 = ReadPoint::EMPTY;
    let mut new = ReadPoint::EMPTY;
    // one point of the next plan entry, read ahead so that the two join where it begins
    let mut ahead: Option<(StoragePoint, usize)> = None;

    let step = window.update_every;
    let mut now_start = window.after - window.granularity;
    let mut now_end = window.after + (step - window.granularity);
    let mut finished = 0usize;
    let mut can_switch = true;
    let mut reads_since_switch = 0usize;
    let mut checked = 0usize;

    while column.values.len() < window.points
        && (finished <= 10 || run.wants_gaps || (can_switch && run.cursors.has_next_entry()))
    {
        if run.cursors.row_expires.is_some_and(|at| now_end >= at) {
            can_switch = run
                .cursors
                .advance(now_end - run.cursors.row_offset, new.sp.end_time);
            reads_since_switch = 0;
        }
        run.row.end = now_end;

        // interpolation can take a tier 0 point before the row that owns it
        if new.added
            && new.tier == 0
            && new.sp.end_time > now_start
            && new.sp.end_time <= now_end
            && new.value.is_finite()
        {
            run.row.reset |= new.sp.flags.contains(SnFlags::RESET);
            run.row.evidence(&new.sp);
        }

        // read all the points that end before this row does
        let mut stuck = 0;
        while stuck < 100 {
            checked += 1;
            if checked.is_multiple_of(4096) {
                stop()?;
            }
            if stuck == 0 {
                last2 = last1;
                last1 = new;
            }

            let next = match ahead.take() {
                Some(point) => {
                    reads_since_switch = 1;
                    Some(point)
                }
                None if run.cursors.finished() => None,
                None => {
                    let tier = run.cursors.tier();
                    reads_since_switch += 1;
                    run.cursors.next().map(|mut sp| {
                        if let Some(read) = column.points_read.get_mut(tier) {
                            *read += 1;
                        }
                        if settings.absolute {
                            make_positive(&mut sp);
                        }
                        (sp, tier)
                    })
                }
            };
            let Some((mut sp, mut tier)) = next else {
                finished += 1;
                if stuck != 0 {
                    last2 = last1;
                    last1 = new;
                }
                new = ReadPoint::EMPTY;
                new.cadence = last1.cadence;
                new.sp.start_time = if last1.synthetic {
                    last1.sp.start_time
                } else {
                    last1.sp.end_time
                };
                new.sp.end_time = now_end;
                break;
            };
            finished = 0;

            let mut prepared_sum = sp.sum;
            let mut cadence = (sp.end_time - sp.start_time).max(0);

            // the point reaches into the next plan entry
            if sp.end_time >= run.cursors.expires {
                can_switch = run
                    .cursors
                    .advance(now_end - run.cursors.row_offset, new.sp.end_time);
                if can_switch {
                    let tier2 = run.cursors.tier();
                    if let Some(mut sp2) = run.cursors.next() {
                        if let Some(read) = column.points_read.get_mut(tier2) {
                            *read += 1;
                        }
                        if settings.absolute {
                            make_positive(&mut sp2);
                        }
                        let finer = tier2 < tier && sp2.start_time < sp.end_time;
                        let finer_total = total_mode && finer;
                        let finer_condition = condition && finer;
                        if sp.start_time > sp2.start_time
                            || ((finer_total || finer_condition) && sp2.start_time <= sp.start_time)
                        {
                            // the old point is useless
                            sp = sp2;
                            tier = tier2;
                            prepared_sum = sp2.sum;
                            cadence = (sp2.end_time - sp2.start_time).max(0);
                        } else {
                            ahead = Some((sp2, tier2));
                            if finer_total || finer_condition {
                                let duration = sp.end_time - sp.start_time;
                                if finer_total && !stored_as_rate && duration > 0 {
                                    prepared_sum *=
                                        (sp2.start_time - sp.start_time) as f64 / duration as f64;
                                }
                                sp.end_time = sp2.start_time;
                            }
                        }
                    }
                }
            }

            new = ReadPoint {
                sp,
                value: f64::NAN,
                cadence: if cadence > 0 {
                    cadence
                } else {
                    run.cursors.tier_interval(tier)
                },
                tier,
                added: false,
                synthetic: false,
            };
            new.value = run.value_of(&sp, stored_as_rate, prepared_sum, now_start);

            if reads_since_switch > 1 && new.sp.start_time == new.sp.end_time {
                new.sp.start_time = new.sp.end_time - run.cursors.tier_interval(run.cursors.tier());
            }
            // the storage does not advance
            if reads_since_switch > 1 && new.sp.end_time <= last1.sp.end_time {
                stuck += 1;
                continue;
            }
            stuck = 0;

            if new.sp.end_time >= now_end {
                // interpolated below
                break;
            }
            if new.sp.end_time > now_start {
                run.add(&new, new.cadence, new.sp.end_time, true);
                new.added = true;
            }
        }
        if stuck != 0 && new.sp.end_time <= last1.sp.end_time {
            new.sp.end_time = now_end;
        }

        let stop_time = match ahead {
            Some((next, _)) if next.start_time >= now_end => next.start_time,
            _ => new.sp.end_time,
        };

        let mut total_remaining = f64::NAN;
        // every row up to the end of the new point
        loop {
            let (current, source_end) = if now_end > new.sp.start_time {
                let mut current = new;
                let source_end = new.sp.end_time;
                new.added = true;
                current.project(&last1, now_end, step, settings.mode);
                if total_mode && current.value.is_finite() {
                    if total_remaining.is_finite() {
                        total_remaining -= current.value;
                    } else {
                        let duration = new.sp.end_time - new.sp.start_time;
                        total_remaining = if duration > 0 {
                            new.value * (new.sp.end_time - now_end) as f64 / duration as f64
                        } else {
                            0.0
                        };
                    }
                }
                (current, source_end)
            } else if now_end <= last1.sp.end_time {
                let mut current = last1;
                let source_end = last1.sp.end_time;
                last1.added = true;
                current.project(&last2, now_end, step, settings.mode);
                (current, source_end)
            } else {
                (ReadPoint::EMPTY, 0)
            };

            let gap_cadence = [current.cadence, new.cadence, last1.cadence]
                .into_iter()
                .find(|&c| c > 0)
                .unwrap_or(0);
            run.row.end = now_end;
            run.add(&current, gap_cadence, source_end, true);
            run.end_row(column);

            if column.values.len() < window.points {
                now_end += step;
            }
            checked += 1;
            if checked.is_multiple_of(4096) {
                stop()?;
            }
            if !(now_end <= stop_time && column.values.len() < window.points) {
                break;
            }
        }
        if column.values.len() >= window.points {
            break;
        }

        // what the point has beyond the last row it was given to
        run.row.end = now_end;
        let next_row_start = now_end - step;
        if condition {
            let covered = run.row_start() + run.row.covered;
            if new.sp.end_time > new.sp.start_time
                && new.sp.start_time.max(covered) < new.sp.end_time.min(now_end)
            {
                run.add(&new, new.cadence, new.sp.end_time, new.tier != 0);
                new.added = true;
            }
        } else if new.sp.end_time > next_row_start
            && new.value.is_finite()
            && if new.added {
                total_mode || (new.tier == 0 && new.sp.start_time < next_row_start)
            } else {
                // No row has had it, as after a gap that no page stores: it is the next row's.
                !total_mode || ahead.is_none()
            }
        {
            let tier0_last = tiers[0].map_or(0, |d| d.last);
            let settle = total_mode || !new.added || new.sp.end_time >= tier0_last;
            let mut carried = new.value;
            if total_mode && new.sp.end_time < now_end {
                carried = if total_remaining.is_finite() {
                    total_remaining
                } else {
                    new.total_in(next_row_start, now_end)
                };
            }
            if carried.is_finite() {
                if settle {
                    run.row.nonzero |= carried != 0.0;
                    run.row.reset |= new.sp.flags.contains(SnFlags::RESET);
                    run.aggregator.add(carried);
                    run.count_once(&new);
                }
                // tier 0 evidence is carried at the top of the row loop
                if new.tier != 0 {
                    run.row.evidence(&new.sp);
                }
            }
            if settle {
                new.added = true;
            }
        }

        now_start = now_end - step;
    }

    column.stats = run.total;
    for stream in run.cursors.streams.into_iter().flatten() {
        buffers.0.push(stream.points);
    }

    while column.values.len() < window.points {
        column.values.push(0.0);
        column.anomaly.push(0.0);
        column.flags.push(ValueFlags::EMPTY);
    }
    Ok(())
}
