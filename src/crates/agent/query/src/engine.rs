// SPDX-License-Identifier: GPL-3.0-or-later
//! From the selected metrics to the table. C: `rrd2rrdr()` and the start of `query_target_create()`.

use std::{
    collections::VecDeque,
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

use nd_base::{STORAGE_TIERS, Seconds};
use nd_storage::Retention;
use nd_timegroup::{Aggregator, TimeGrouping, Unit, Window as GroupWindow};

use crate::execute::{Buffers, Prepared, Samples, Settings, prepare, run};
use crate::flags::{DimFlags, Options, ValueFlags};
use crate::group::{self, Grouping, Member, Source, Units};
use crate::limit;
use crate::plan::{self, TierData, Tiers};
use crate::request::{
    Control, MetricInput, Pass, QueryError, Request, Role, Tier, percentage_of_group,
};
use crate::stats::Stats;
use crate::summary;
use crate::table::{Column, DbStats, MetricReport, Table, Trimming, shorter};
use crate::threads;
use crate::window::{self, Database, Timeframe, WindowRequest};

/// The most metrics a thread takes at a time; their results travel together, which costs fewer wake-ups.
const CHUNK: usize = 32;
/// Chunks of one thread that may wait for their turn.
const QUEUED: usize = 2;
/// The rows of single metrics that the threads of one query may hold, about 70 MB of them.
const IN_FLIGHT: usize = 1 << 22;
/// Cursors each thread keeps open ahead, so that the engines can load them.
const LOOKAHEAD: usize = 4;
/// The stored points that make a thread worth starting. To start and end one takes about as long as to read a few thousand
/// points. This is more because processor time counts too; with twice as many, some large queries took 18 to 35 % longer.
const POINTS_PER_THREAD: usize = 1 << 15;
/// What a metric costs besides its points, as a number of points: cursors, plan, place in the answer.
const METRIC_POINTS: usize = 1 << 7;

/// One metric that has something in the window.
struct Candidate<'a> {
    index: usize,
    input: &'a MetricInput,
    tiers: Tiers<'a>,
    flags: DimFlags,
}

pub(crate) fn stopped(control: &Control) -> Result<(), QueryError> {
    if control.cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(QueryError::Cancelled);
    }
    match control.deadline {
        Some(deadline) if Instant::now() >= deadline => Err(QueryError::Timeout),
        _ => Ok(()),
    }
}

pub(crate) fn aggregator(
    request_grouping: TimeGrouping,
    options: &str,
    smoothing: &nd_timegroup::Smoothing,
    window: &window::Window,
) -> Aggregator {
    Aggregator::new(
        request_grouping,
        options,
        &GroupWindow {
            points: window.points,
            group: window.group,
            resampling_group: window.resampling_group,
            resampling_divisor: window.resampling_divisor,
        },
        smoothing,
    )
}

impl DbStats {
    /// Adds what the tiers of a metric keep. Metrics that have nothing in the window of a query count for this too.
    pub fn cover(&mut self, input: &MetricInput) {
        for (stats, tier) in self.tiers.iter_mut().zip(&input.tiers) {
            if let Some(tier) = tier {
                let data = TierData::new(&*tier.metric, tier.update_every);
                stats.cover(&data);
            }
        }
    }

    /// No tier keeps data of the window.
    pub fn keeps_nothing_of(&self, after: Seconds, before: Seconds) -> bool {
        let mut tiers = self.tiers.iter().filter(|tier| tier.last != 0);
        tiers.all(|tier| before < tier.first || after > tier.last)
    }
}

/// The units the request replaces those of the metrics with. `options` are those in effect.
fn replaced_units(
    request: &Request,
    options: Options,
    percentage_of_group: bool,
) -> Option<&'static str> {
    let percentage = options.contains(Options::PERCENTAGE) && !options.contains(Options::RAW);
    if percentage || percentage_of_group {
        return Some("%");
    }
    request.grouping.traits().unit.replacement()
}

/// The threads of a query and the metrics each takes at a time, so that what they hold stays within
/// [`IN_FLIGHT`]: the memory must not grow with metrics times rows.
fn share(metrics: usize, rows: usize, threads: usize) -> (usize, usize) {
    // a thread holds the chunk it fills, the queued ones, the one being consumed and the metric it runs
    const HELD: usize = QUEUED + 2;
    let columns = IN_FLIGHT / rows.max(1);
    let threads = threads.min(columns / (HELD + 1)).max(1);
    let chunk = (columns / threads).saturating_sub(1) / HELD;
    // few metrics with much to read are spread over the threads too
    let chunk = chunk.min(metrics.div_ceil(threads)).clamp(1, CHUNK);
    (threads.min(metrics.div_ceil(chunk)), chunk)
}

/// How many threads, at most `most`, get enough to read to be worth starting. Zero or one: none is.
fn earned_threads(settings: &Settings, candidates: &[&Candidate], most: usize) -> usize {
    if most < 2 {
        return most;
    }
    let window = &settings.window;
    let enough = most.saturating_mul(POINTS_PER_THREAD);
    let mut points = 0;
    for candidate in candidates {
        let plan = plan::build(
            &candidate.tiers,
            settings.forced_tier,
            window.after,
            window.before,
            window.points,
        );
        let stored = plan.map_or(0, |plan| plan.stored_points(&candidate.tiers));
        points += METRIC_POINTS + stored;
        // a large query is not walked twice
        if points >= enough {
            return most;
        }
    }
    points / POINTS_PER_THREAD
}

/// Runs the metrics of one thread: the chunks `first`, `first + step` and so on.
struct Worker<'a, 'c> {
    settings: Settings,
    candidates: &'c [&'c Candidate<'a>],
    control: &'c Control<'c>,
    aggregator: Aggregator,
    chunk: usize,
}

impl Worker<'_, '_> {
    fn work(
        mut self,
        first: usize,
        step: usize,
        mut emit: impl FnMut(&mut Samples, Duration) -> Result<(), QueryError>,
    ) -> Result<(), QueryError> {
        let mut buffers = Buffers::default();
        let mut samples = Samples::default();
        let mut ready: VecDeque<Prepared> = VecDeque::with_capacity(LOOKAHEAD);
        let mut upcoming = self
            .candidates
            .chunks(self.chunk)
            .skip(first)
            .step_by(step)
            .flatten()
            .copied();
        loop {
            while ready.len() < LOOKAHEAD {
                let Some(candidate) = upcoming.next() else {
                    break;
                };
                let prepared = prepare(
                    &self.settings,
                    &candidate.tiers,
                    candidate.input.stored_as_rate,
                    candidate.input.last_value,
                    &mut buffers,
                );
                ready.push_back(prepared);
            }
            let Some(prepared) = ready.pop_front() else {
                return Ok(());
            };
            stopped(self.control)?;
            let started = Instant::now();
            let control = self.control;
            run(
                &self.settings,
                prepared,
                &mut self.aggregator,
                &mut samples,
                &mut buffers,
                &|| stopped(control),
            )?;
            emit(&mut samples, started.elapsed())?;
        }
    }
}

/// Runs every candidate and hands the results over in their order, on the calling thread.
fn run_all(
    settings: Settings,
    aggregator: &Aggregator,
    candidates: &[&Candidate],
    control: &Control,
    mut consume: impl FnMut(usize, &Samples, Duration),
) -> Result<(), QueryError> {
    let points = settings.window.points;
    let (most, chunk) = share(candidates.len(), points, control.threads);
    let worker = |chunk| Worker {
        settings,
        candidates,
        control,
        aggregator: aggregator.clone(),
        chunk,
    };
    let wanted = earned_threads(&settings, candidates, most);
    // held until the end, also when the query has no other threads
    let grant = threads::claim(wanted.saturating_sub(1), control.threads);
    if grant.others() > 0 {
        // the calling thread only waits for them, so one more takes its place
        let (threads, chunk) = share(candidates.len(), points, grant.others() + 1);
        let worker = || worker(chunk);
        if let Some(result) = run_on_threads(threads, chunk, worker, &mut consume) {
            return result;
        }
    }
    let mut next = 0;
    worker(chunk).work(0, 1, |samples, duration| {
        consume(next, samples, duration);
        next += 1;
        Ok(())
    })
}

/// [`run_all`] with `threads` of its own. None, with nothing consumed, when the system starts no more threads.
fn run_on_threads<'a, 'c>(
    threads: usize,
    chunk: usize,
    worker: impl Fn() -> Worker<'a, 'c>,
    consume: &mut impl FnMut(usize, &Samples, Duration),
) -> Option<Result<(), QueryError>>
where
    'a: 'c,
{
    let chunks = worker().candidates.len().div_ceil(chunk);
    std::thread::scope(|scope| {
        let receivers: std::io::Result<Vec<_>> = (0..threads)
            .map(|first| {
                // the bound keeps the results that wait for their turn few
                let (send, receive) = mpsc::sync_channel(QUEUED);
                // the buffers come back: allocating them on one thread and freeing on another does not scale
                let (give_back, returned) = mpsc::channel::<Vec<(Samples, Duration)>>();
                let worker = worker();
                let thread = std::thread::Builder::new().spawn_scoped(scope, move || {
                    let mut batch = Vec::with_capacity(chunk);
                    // every chunk is full but the last one of the query
                    let total = worker.candidates.len();
                    let mut left = (first..chunks)
                        .step_by(threads)
                        .map(|i| chunk.min(total - i * chunk));
                    let mut size = left.next().unwrap_or(0);
                    let mut spare: Vec<Samples> = Vec::new();
                    let result = worker.work(first, threads, |samples, duration| {
                        if spare.is_empty() {
                            spare.extend(returned.try_iter().flatten().map(|(samples, _)| samples));
                        }
                        let mut full = spare.pop().unwrap_or_default();
                        std::mem::swap(samples, &mut full);
                        batch.push((full, duration));
                        if batch.len() < size {
                            return Ok(());
                        }
                        size = left.next().unwrap_or(0);
                        send.send(Ok(std::mem::replace(&mut batch, Vec::with_capacity(chunk))))
                            .map_err(|_| QueryError::Cancelled)
                    });
                    if let Err(error) = result {
                        // nobody listens when the query already failed
                        let _ = send.send(Err(error));
                    }
                });
                thread.map(|_| (receive, give_back))
            })
            .collect();
        // the threads that did start end when nobody listens
        let receivers = receivers.ok()?;
        let mut i = 0;
        let mut merge = || {
            for chunk in 0..chunks {
                let (receive, give_back) =
                    receivers.get(chunk % threads).ok_or(QueryError::Internal)?;
                let batch = receive.recv().map_err(|_| QueryError::Internal)??;
                for (samples, duration) in &batch {
                    consume(i, samples, *duration);
                    i += 1;
                }
                // the worker may be done already
                let _ = give_back.send(batch);
            }
            Ok(())
        };
        let result = merge();
        // before the scope waits for the threads: one that waits for room must see that nobody listens
        drop(receivers);
        Some(result)
    })
}

/// Answers a data query. `metrics` are the selected dimensions, with those the selection left out as
/// [`Role::Excluded`].
pub fn execute(
    request: &Request,
    metrics: &[MetricInput],
    control: &Control,
) -> Result<Table, QueryError> {
    execute_observed(request, metrics, control, |_, _| {})
}

/// The metrics that have something in the window, and what the tiers keep.
struct Survey<'a> {
    /// In the order of the input. Excluded dimensions are here too: the answer lists them.
    candidates: Vec<Candidate<'a>>,
    db: DbStats,
    /// What the candidates keep that are queried.
    kept: Option<Retention>,
}

fn survey<'a>(
    request: &Request,
    metrics: &'a [MetricInput],
    control: &Control,
) -> Result<Survey<'a>, QueryError> {
    let timeframe = Timeframe::new(request.after, request.before, request.now);
    let tier_count = metrics.iter().map(|m| m.tiers.len()).max().unwrap_or(0);
    let mut db = DbStats {
        tier_count: tier_count.min(STORAGE_TIERS),
        ..DbStats::default()
    };
    let mut kept = None;
    let mut candidates = Vec::with_capacity(metrics.len());
    for (index, input) in metrics.iter().enumerate() {
        if index % 64 == 63 {
            stopped(control)?;
        }
        let mut tiers: Tiers = [None; STORAGE_TIERS];
        for (slot, tier) in tiers.iter_mut().zip(&input.tiers) {
            let data = |tier: &'a Tier| TierData::new(&*tier.metric, tier.update_every);
            *slot = tier.as_ref().map(data);
        }
        let mut flags = match input.role {
            Role::Selected => DimFlags::SELECTED,
            Role::Named => DimFlags::SELECTED | DimFlags::NONZERO,
            Role::Hidden => DimFlags::HIDDEN,
            Role::Excluded => DimFlags::empty(),
        };
        // an excluded dimension is taken on the selection's word: it may be collected without stored data
        if input.role != Role::Excluded {
            for (stats, data) in db.tiers.iter_mut().zip(&tiers) {
                if let Some(data) = data {
                    stats.cover(data);
                }
            }
            let data = || tiers.iter().flatten();
            let of_metric = data().fold(None, |all, data| plan::join(all, data.kept));
            let interval = data().fold(0, |all, data| shorter(all, data.update_every));
            if !timeframe.matches_kept(of_metric, interval) {
                continue;
            }
            kept = plan::join(kept, of_metric);
            flags.set(DimFlags::NOT_RATE, !input.stored_as_rate);
            let interval = Seconds::from(input.instance.update_every);
            if db.update_every == 0 || interval < db.update_every {
                db.update_every = interval;
            }
        }
        candidates.push(Candidate {
            index,
            input,
            tiers,
            flags,
        });
    }
    if let Some(kept) = kept {
        (db.first, db.last) = (kept.first, kept.last);
    }
    if let Some(whole) = request.shortest_update_every.filter(|&u| u > 0)
        && (db.update_every == 0 || whole < db.update_every)
    {
        db.update_every = whole;
    }
    Ok(Survey {
        candidates,
        db,
        kept,
    })
}

/// The passes as they run, and the options in effect, which some groupings change.
fn passes_and_options(request: &Request) -> (Option<[Pass; 2]>, Options) {
    let mut options = request.options;
    let passes = request.group_by.as_ref().map(|passes| {
        if group::forces_absolute(passes, request.options) {
            options |= Options::ABSOLUTE;
        }
        if percentage_of_group(passes) {
            options.remove(Options::PERCENTAGE);
        }
        group::normalize(passes)
    });
    (passes, options)
}

/// The cells of an answer with a column for each metric.
struct Cells {
    width: usize,
    values: Vec<f64>,
    anomaly: Vec<f64>,
    flags: Vec<ValueFlags>,
}

impl Cells {
    fn new(rows: usize, width: usize) -> Self {
        let cells = rows * width;
        Self {
            width,
            values: vec![0.0; cells],
            anomaly: vec![0.0; cells],
            flags: vec![ValueFlags::default(); cells],
        }
    }

    fn set(&mut self, column: usize, samples: &Samples) {
        fn copy<T: Copy>(from: &[T], to: &mut [T], column: usize, width: usize) {
            let cells = to.iter_mut().skip(column).step_by(width.max(1));
            for (cell, &value) in cells.zip(from) {
                *cell = value;
            }
        }
        copy(&samples.values, &mut self.values, column, self.width);
        copy(&samples.anomaly, &mut self.anomaly, column, self.width);
        copy(&samples.flags, &mut self.flags, column, self.width);
    }
}

/// Where the rows of each metric go.
// there is one for each query
#[allow(clippy::large_enum_variant)]
enum Sink {
    /// v1: a column for each.
    PerMetric(Cells),
    /// v2 and v3: to the groups of the first pass.
    Grouped(Grouping),
}

impl Sink {
    /// Takes the rows of queried metric `i`, whose totals are `stats` and get positive in a group. Returns its column.
    fn take(
        &mut self,
        table: &mut Table,
        i: usize,
        samples: &Samples,
        flags: DimFlags,
        stats: &mut Stats,
    ) -> Option<usize> {
        match self {
            Self::PerMetric(cells) => {
                if let Some(column) = table.columns.get_mut(i) {
                    column.flags = flags;
                    column.stored = *stats;
                }
                cells.set(i, samples);
                table.min = table.min.min(samples.min);
                table.max = table.max.max(samples.max);
                Some(i)
            }
            Self::Grouped(grouping) => {
                if !samples.status.contains(DimFlags::FAILED) {
                    grouping.add(
                        i,
                        &Source {
                            values: &samples.values,
                            anomaly: &samples.anomaly,
                            flags: &samples.flags,
                            offset: 0,
                            stride: 1,
                            counts: &[],
                            anomaly_counts: &[],
                            status: flags,
                            stats: *stats,
                        },
                    );
                    // totals over different dimensions are of magnitudes
                    stats.make_positive();
                    table.totals.merge(stats);
                }
                grouping.slot(i)
            }
        }
    }

    /// Whether the option `nonzero` leaves something of this metric.
    /// As C: a v1 answer does not learn what the query found to be nonzero, only what naming a dimension preset, so
    /// `nonzero` is dropped there unless dimensions were named.
    fn is_nonzero(&self, report: &MetricReport) -> bool {
        match self {
            Self::PerMetric(_) => report.role == Role::Named,
            Self::Grouped(_) => report.flags.contains(DimFlags::NONZERO),
        }
    }

    /// Moves the cells into the table.
    fn finish(self, table: &mut Table, members: &[Member], units: Units) -> Result<(), QueryError> {
        match self {
            Self::PerMetric(cells) => {
                (table.values, table.anomaly, table.flags) =
                    (cells.values, cells.anomaly, cells.flags);
                Ok(())
            }
            Self::Grouped(grouping) => finish_groups(table, grouping, members, units),
        }
    }
}

/// Runs the passes after the first one, and cuts off the newest rows if they are not complete.
fn finish_groups(
    table: &mut Table,
    mut grouping: Grouping,
    members: &[Member],
    units: Units,
) -> Result<(), QueryError> {
    let raw = table.options.contains(Options::RAW);
    let mut grid = grouping.finish_passes(members, raw);
    let passes = table.group_by.clone().ok_or(QueryError::Internal)?;
    let finish = group::Finish {
        passes: &passes,
        raw,
    };
    (table.min, table.max) = group::finish(&mut grid, &finish, units);
    table.label_keys = std::mem::take(&mut grouping.label_keys);
    table.columns = grid.columns;
    table.values = grid.values;
    table.anomaly = grid.anomaly;
    table.flags = grid.flags;
    table.counts = grid.counts;
    table.hidden = grid.hidden;

    // the newest rows may still be missing the slowest collectors
    let window = table.window;
    let intervals = members.iter().map(|m| m.input.instance.update_every);
    let newest = Seconds::from(intervals.max().unwrap_or(0)) * 2;
    let expected_after = if !raw && window.before >= window.now - newest {
        window.before - newest
    } else {
        window.before
    };
    table.trimming = Trimming {
        max_update_every: newest,
        expected_after,
        trimmed_after: window.before,
    };
    if expected_after < window.before
        && let Some((rows, after)) = group::trim(table, expected_after)
    {
        table.rows = rows;
        table.trimming.trimmed_after = after;
    }
    let values_nonzero = table.columns.iter().any(|c| {
        c.flags.contains(DimFlags::QUERIED)
            && c.view.count > 0
            && (c.view.min != 0.0 || c.view.max != 0.0)
    });
    if !values_nonzero {
        table.options.remove(Options::NONZERO);
    }
    Ok(())
}

/// [`execute`], which tells `progress` how many of the metrics it has to query are done: once with 0, then after each.
/// The calls come on the calling thread, however many threads query.
pub fn execute_observed(
    request: &Request,
    metrics: &[MetricInput],
    control: &Control,
    mut progress: impl FnMut(usize, usize),
) -> Result<Table, QueryError> {
    request.check().map_err(|_| QueryError::InvalidCondition)?;
    stopped(control)?;

    let Survey {
        candidates,
        db,
        kept,
    } = survey(request, metrics, control)?;
    let (excluded, queried): (Vec<&Candidate>, Vec<&Candidate>) = candidates
        .iter()
        .partition(|c| c.input.role == Role::Excluded);
    let (passes, options) = passes_and_options(request);

    let forced_tier = request.tier.filter(|&t| t < db.tier_count);
    let tier_update_every = forced_tier.filter(|&t| t > 0).map(|t| {
        let tiers = queried.iter().filter_map(|c| c.tiers.get(t)?.as_ref());
        let intervals = tiers.map(|tier| tier.update_every).filter(|&u| u > 0);
        intervals.min().unwrap_or(db.update_every)
    });
    let window = window::calculate(
        &WindowRequest {
            after: request.after,
            before: request.before,
            points: request.points,
            now: request.now,
            resampling: request.resampling,
            options,
            latest: request.grouping == TimeGrouping::Latest,
        },
        &Database {
            kept,
            update_every: db.update_every,
            tier_update_every,
        },
    )
    .ok_or(QueryError::InvalidWindow)?;
    let settings = Settings::new(
        window,
        request.grouping,
        options,
        forced_tier,
        request.priority,
        request.resampling,
    );
    let aggregator = aggregator(
        request.grouping,
        &request.grouping_options,
        &request.smoothing,
        &window,
    );
    let of_group = passes
        .as_ref()
        .is_some_and(group::calculates_percentage_of_group);
    let units = Units {
        replaced: replaced_units(request, options, of_group),
        volume: request.grouping.traits().unit == Unit::Volume,
    };

    let members: Vec<Member> = queried
        .iter()
        .map(|c| Member {
            input: c.input,
            flags: c.flags,
        })
        .collect();
    // the memory of the answer is bounded before any of it is taken; the groups are not known yet
    let width = if passes.is_some() { 1 } else { members.len() };
    let cells = window.points.checked_mul(width.max(1));
    if cells.is_none_or(|cells| cells > control.max_cells) {
        return Err(QueryError::TooLarge);
    }
    let mut sink = match &passes {
        Some(passes) => Sink::Grouped(Grouping::new(
            passes.clone(),
            &group::Setup {
                members: &members,
                options,
                units,
                points: window.points,
                max_cells: control.max_cells,
                control,
            },
        )?),
        None => Sink::PerMetric(Cells::new(window.points, width)),
    };
    let columns = match &sink {
        Sink::PerMetric(_) => queried.iter().map(|c| column_of(c, units)).collect(),
        Sink::Grouped(_) => Vec::new(),
    };
    let mut table = Table {
        window,
        options,
        replaced_units: units.replaced,
        group_by: passes.map(Arc::new),
        rows: window.points,
        columns,
        values: Vec::new(),
        anomaly: Vec::new(),
        flags: Vec::new(),
        counts: Vec::new(),
        hidden: Vec::new(),
        min: f64::NAN,
        max: f64::NAN,
        label_keys: Vec::new(),
        trimming: Default::default(),
        cardinality: None,
        db,
        totals: Stats::default(),
        summary: Default::default(),
        metrics: Vec::new(),
        points_read: 0,
        points_generated: 0,
    };

    let mut reports: Vec<MetricReport> = Vec::with_capacity(candidates.len());
    progress(0, queried.len());
    run_all(
        settings,
        &aggregator,
        &queried,
        control,
        |i, samples, duration| {
            progress(i + 1, queried.len());
            let Some(candidate) = queried.get(i) else {
                return;
            };
            let counts = samples.queries.iter().zip(&samples.points_read);
            for (tier, (queries, points)) in table.db.tiers.iter_mut().zip(counts) {
                tier.queries += queries;
                tier.points += points;
                table.points_read += points;
            }
            table.points_generated += samples.values.len() as u64;
            let flags = candidate.flags | samples.status;
            let mut stats = samples.stats;
            let column = sink.take(&mut table, i, samples, flags, &mut stats);
            reports.push(MetricReport {
                input: candidate.index,
                role: candidate.input.role,
                flags,
                stats,
                column,
                plan: samples.plan,
                duration,
            });
        },
    )?;

    let mut answered = reports
        .iter()
        .filter(|r| r.flags.contains(DimFlags::QUERIED))
        .peekable();
    if answered.peek().is_some() && !answered.any(|report| sink.is_nonzero(report)) {
        table.options.remove(Options::NONZERO);
    }
    sink.finish(&mut table, &members, units)?;
    if table.options.contains(Options::PERCENTAGE) && !table.options.contains(Options::RAW) {
        group::percentage_of_total(&mut table);
    }

    reports.extend(excluded.iter().map(|c| MetricReport {
        input: c.index,
        role: Role::Excluded,
        flags: DimFlags::empty(),
        stats: Stats::default(),
        column: None,
        plan: Default::default(),
        duration: Duration::ZERO,
    }));
    reports.sort_by_key(|r| r.input);
    table.summary = summary::build(metrics, &reports);
    table.metrics = reports;
    limit::apply(&mut table, request.cardinality_limit, control)?;
    stopped(control)?;
    Ok(table)
}

/// The column of a metric in an answer that does not group.
fn column_of(candidate: &Candidate, units: Units) -> Column {
    let input = candidate.input;
    let source_units = &input.instance.units;
    Column {
        id: input.id.to_string(),
        name: input.name.to_string(),
        units: units.of(input.stored_as_rate, source_units).to_string(),
        source_units: source_units.clone(),
        priority: input.priority,
        flags: candidate.flags,
        source: Some(candidate.index),
        ..Column::default()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::testing::{START, inputs};

    fn candidates(inputs: &[MetricInput]) -> Vec<Candidate<'_>> {
        inputs
            .iter()
            .enumerate()
            .map(|(index, input)| {
                let mut tiers: Tiers = [None; STORAGE_TIERS];
                tiers[0] = input.tiers[0]
                    .as_ref()
                    .map(|t| TierData::new(&*t.metric, t.update_every));
                Candidate {
                    index,
                    input,
                    tiers,
                    flags: DimFlags::SELECTED,
                }
            })
            .collect()
    }

    /// A query for each second that [`inputs`] has.
    fn all_rows(seconds: Seconds) -> (Request, Settings) {
        let request = Request::new(START, START + seconds, 0, START + seconds + 100);
        let database = Database {
            kept: Some(Retention {
                first: START + 1,
                last: START + seconds,
            }),
            update_every: 1,
            tier_update_every: None,
        };
        let window = window::calculate(
            &WindowRequest {
                after: request.after,
                before: request.before,
                points: 0,
                now: request.now,
                resampling: 0,
                options: request.options,
                latest: false,
            },
            &database,
        )
        .unwrap();
        let settings = Settings::new(
            window,
            request.grouping,
            request.options,
            None,
            request.priority,
            0,
        );
        (request, settings)
    }

    #[test]
    fn what_the_threads_hold_does_not_grow_with_the_metrics() {
        const METRICS: usize = 300;
        const ROWS: usize = 1 << 16;
        const THREADS: usize = 8;
        let seconds = ROWS as Seconds;
        let opened = Arc::new(AtomicUsize::new(0));
        let inputs = inputs(METRICS, seconds, &opened);
        let candidates = candidates(&inputs);
        let candidates: Vec<&Candidate> = candidates.iter().collect();
        let (request, settings) = all_rows(seconds);
        assert!(settings.window.points >= ROWS);
        let aggregator = aggregator(request.grouping, "", &request.smoothing, &settings.window);
        let control = Control {
            threads: THREADS,
            ..Control::default()
        };

        let (mut consumed, mut most) = (0, 0);
        let consume = |i: usize, samples: &Samples, _| {
            assert_eq!(i, consumed);
            assert_eq!(samples.values.last(), Some(&(i as f64)));
            // let the threads run as far ahead as they can
            if i == 0 {
                let mut seen = 0;
                while seen != opened.load(Ordering::SeqCst) {
                    seen = opened.load(Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            most = most.max(opened.load(Ordering::SeqCst) - consumed);
            consumed += 1;
        };
        run_all(settings, &aggregator, &candidates, &control, consume).unwrap();
        assert_eq!(consumed, METRICS);
        assert!(most > LOOKAHEAD + 1, "it ran on the calling thread");
        // and the cursors opened ahead, which hold no rows yet
        let limit = IN_FLIGHT / ROWS + THREADS * LOOKAHEAD;
        assert!(most <= limit, "{most} metrics in flight, at most {limit}");
    }

    #[test]
    fn threads_must_be_worth_it() {
        let earned = |metrics, seconds, most| {
            let inputs = inputs(metrics, seconds, &Arc::default());
            let candidates = candidates(&inputs);
            let candidates: Vec<&Candidate> = candidates.iter().collect();
            earned_threads(&all_rows(seconds).1, &candidates, most)
        };
        let enough = POINTS_PER_THREAD as Seconds;
        assert_eq!(earned(3, enough, 8), 3);
        assert_eq!(earned(20, enough, 8), 8);
        assert_eq!(earned(20, enough, 1), 1);
        // few points, and only many metrics make up for that
        assert_eq!(earned(100, 60, 8), 0);
        assert_eq!(earned(1000, 60, 8), 5);
    }

    #[test]
    fn metrics_are_shared_out_in_chunks() {
        assert_eq!(share(5000, 600, 16), (16, CHUNK));
        assert_eq!(share(100, 600, 4), (4, 25));
        assert_eq!(share(10, 600, 4), (4, 3));
    }
}
