// SPDX-License-Identifier: GPL-3.0-or-later
//! From the selected metrics to the table. C: `rrd2rrdr()` and the start of `query_target_create()`.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use nd_base::{STORAGE_TIERS, Seconds};
use nd_timegroup::{Aggregator, TimeGrouping, Window as GroupWindow};

use crate::execute::{Buffers, Column as Samples, Prepared, Settings, prepare, run};
use crate::flags::{DimFlags, Options};
use crate::group::{self, Grouping, Member, Source, Units};
use crate::limit;
use crate::plan::{TierData, Tiers};
use crate::request::{Control, MetricInput, Pass, QueryError, Request, Role, percentage_of_group};
use crate::stats::Stats;
use crate::summary;
use crate::table::{Column, DbStats, MetricReport, Table, Trimming};
use crate::window::{self, Database, Timeframe, WindowRequest};

/// The most metrics a thread takes at a time; their results travel together, which costs fewer wake-ups.
const CHUNK: usize = 32;
/// Chunks of one thread that may wait for their turn.
const QUEUED: usize = 2;
/// The rows of single metrics that the threads of one query may hold, about 70 MB of them.
const IN_FLIGHT: usize = 1 << 22;
/// Cursors each thread keeps open ahead, so that the engines can load them.
const LOOKAHEAD: usize = 4;
/// Fewer metrics than this are not worth starting threads for.
const PARALLEL_FROM: usize = 64;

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
                stats.cover(data.first, data.last, data.update_every);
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
    match request.grouping {
        TimeGrouping::Cv | TimeGrouping::PercentageOfSamples | TimeGrouping::PercentageOfTime => {
            Some("%")
        }
        TimeGrouping::NumberOfFlaps => Some("flaps"),
        TimeGrouping::NumberOfTimes => Some("events"),
        _ => None,
    }
}

/// The threads of a query and the metrics each takes at a time, so that what they hold stays within
/// [`IN_FLIGHT`]: the memory must not grow with metrics times rows.
fn share(metrics: usize, rows: usize, threads: usize) -> (usize, usize) {
    // a thread holds the chunk it fills, the queued ones, the one being consumed and the metric it runs
    const HELD: usize = QUEUED + 2;
    let columns = IN_FLIGHT / rows.max(1);
    let threads = threads.min(columns / (HELD + 1)).max(1);
    let chunk = (columns / threads).saturating_sub(1) / HELD;
    let chunk = chunk.clamp(1, CHUNK);
    (threads.min(metrics.div_ceil(chunk)), chunk)
}

/// The threads that queries have started besides their own, in the whole daemon. Without a common limit each thread of
/// the web server would start one per processor.
static STARTED: Budget = Budget(AtomicUsize::new(0));

struct Budget(AtomicUsize);

/// Threads of the budget, returned when dropped.
struct Grant<'a> {
    budget: &'a Budget,
    threads: usize,
}

impl Budget {
    /// Up to `wanted` of the `limit` threads. None when fewer than two are left: one thread more only costs.
    fn take(&self, wanted: usize, limit: usize) -> Option<Grant<'_>> {
        let grant = |used: usize| wanted.min(limit.saturating_sub(used));
        // `try_update`, its new name, is newer than the compiler that this code still builds with
        #[allow(deprecated)]
        let used = self
            .0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                (grant(used) >= 2).then(|| used + grant(used))
            });
        used.ok().map(|used| Grant {
            budget: self,
            threads: grant(used),
        })
    }
}

impl Drop for Grant<'_> {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.threads, Ordering::Relaxed);
    }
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
        let mut ready: VecDeque<(&Candidate, Prepared)> = VecDeque::with_capacity(LOOKAHEAD);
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
                    candidate.input.last_value,
                    &mut buffers,
                );
                ready.push_back((candidate, prepared));
            }
            let Some((candidate, prepared)) = ready.pop_front() else {
                return Ok(());
            };
            stopped(self.control)?;
            let started = Instant::now();
            let control = self.control;
            run(
                &self.settings,
                prepared,
                &candidate.tiers,
                candidate.input.stored_as_rate,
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
    let (wanted, chunk) = share(candidates.len(), points, control.threads);
    let worker = |chunk| Worker {
        settings,
        candidates,
        control,
        aggregator: aggregator.clone(),
        chunk,
    };
    if candidates.len() >= PARALLEL_FROM
        && let Some(grant) = STARTED.take(wanted, control.threads)
    {
        let (threads, chunk) = share(candidates.len(), points, grant.threads);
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

    let timeframe = Timeframe::new(request.after, request.before, request.now);
    let tier_count = metrics
        .iter()
        .map(|m| m.tiers.len())
        .max()
        .unwrap_or(0)
        .min(STORAGE_TIERS);
    let mut db = DbStats {
        tier_count,
        ..DbStats::default()
    };

    let mut candidates = Vec::with_capacity(metrics.len());
    for (index, input) in metrics.iter().enumerate() {
        if index % 64 == 63 {
            stopped(control)?;
        }
        let mut tiers: Tiers = [None; STORAGE_TIERS];
        for (slot, tier) in tiers.iter_mut().zip(&input.tiers) {
            *slot = tier
                .as_ref()
                .map(|t| TierData::new(&*t.metric, t.update_every));
        }
        let (mut first, mut last, mut update_every) = (0, 0, 0);
        for data in tiers.iter().flatten() {
            if first == 0 || (data.first != 0 && data.first < first) {
                first = data.first;
            }
            last = last.max(data.last);
            if update_every == 0 || (data.update_every != 0 && data.update_every < update_every) {
                update_every = data.update_every;
            }
        }
        let present = tiers.iter().any(Option::is_some);
        let matches = present && timeframe.matches(first, last, update_every);
        let queried = input.role != Role::Excluded;
        if queried {
            for (stats, data) in db.tiers.iter_mut().zip(&tiers) {
                let Some(data) = data else { continue };
                stats.cover(data.first, data.last, data.update_every);
            }
        }
        // an excluded dimension is taken on the selection's word: it may be collected without stored data
        if !matches && queried {
            continue;
        }
        let mut flags = match input.role {
            Role::Selected => DimFlags::SELECTED,
            Role::Named => DimFlags::SELECTED | DimFlags::NONZERO,
            Role::Hidden => DimFlags::HIDDEN,
            Role::Excluded => DimFlags::empty(),
        };
        if queried {
            if !input.stored_as_rate {
                flags |= DimFlags::NOT_RATE;
            }
            if db.first == 0 || first < db.first {
                db.first = first;
            }
            if db.last == 0 || last > db.last {
                db.last = last;
            }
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

    if let Some(whole) = request.shortest_update_every.filter(|&u| u > 0)
        && (db.update_every == 0 || whole < db.update_every)
    {
        db.update_every = whole;
    }

    let has_percentage = request.group_by.as_ref().is_some_and(percentage_of_group);
    let mut options = request.options;
    let passes: Option<[Pass; 2]> = request.group_by.as_ref().map(|passes| {
        if group::forces_absolute(passes, request.options) {
            options |= Options::ABSOLUTE;
        }
        group::normalize(passes)
    });
    if has_percentage {
        options.remove(Options::PERCENTAGE);
    }

    let queried: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| c.input.role != Role::Excluded)
        .collect();
    let forced_tier = request.tier.filter(|&t| t < tier_count);
    let tier_update_every = forced_tier.filter(|&t| t > 0).map(|t| {
        queried
            .iter()
            .filter_map(|c| c.tiers.get(t).copied().flatten())
            .map(|d| d.update_every)
            .filter(|&u| u > 0)
            .min()
            .unwrap_or(db.update_every)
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
            first: db.first,
            last: db.last,
            update_every: db.update_every,
            tier_update_every,
        },
    )
    .ok_or(QueryError::InvalidWindow)?;

    let units = Units {
        replaced: replaced_units(
            request,
            options,
            passes
                .as_ref()
                .is_some_and(group::calculates_percentage_of_group),
        ),
        volume: request.grouping == TimeGrouping::Sum,
    };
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

    // the memory of the answer is bounded before any of it is taken
    let fits = |columns: usize| {
        window
            .points
            .checked_mul(columns.max(1))
            .is_some_and(|cells| cells <= control.max_cells)
    };

    let members: Vec<Member> = queried
        .iter()
        .map(|c| Member {
            input: c.input,
            flags: c.flags,
        })
        .collect();
    let mut grouping = match &passes {
        Some(_) if !fits(1) => return Err(QueryError::TooLarge),
        Some(passes) => Some(Grouping::new(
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
        None => None,
    };

    let mut table = Table {
        window,
        options,
        replaced_units: units.replaced,
        group_by: passes.map(Arc::new),
        rows: window.points,
        columns: Vec::new(),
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

    // v1: a column per metric
    if grouping.is_none() {
        let width = members.len();
        if !fits(width) {
            return Err(QueryError::TooLarge);
        }
        table.columns = queried
            .iter()
            .map(|c| Column {
                id: c.input.id.to_string(),
                name: c.input.name.to_string(),
                units: units
                    .of(c.input.stored_as_rate, &c.input.instance.units)
                    .to_string(),
                source_units: c.input.instance.units.clone(),
                priority: c.input.priority,
                flags: c.flags,
                source: Some(c.index),
                ..Column::default()
            })
            .collect();
        let cells = window.points * width;
        table.values = vec![0.0; cells];
        table.anomaly = vec![0.0; cells];
        table.flags = vec![Default::default(); cells];
    }

    let mut reports: Vec<MetricReport> = Vec::with_capacity(queried.len());
    let width = members.len();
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
            let flags = candidate.flags | samples.status;
            let mut stats = samples.stats;
            for (tier, stats) in table.db.tiers.iter_mut().enumerate() {
                stats.queries += samples.queries.get(tier).copied().unwrap_or(0);
                stats.points += samples.points_read.get(tier).copied().unwrap_or(0);
            }
            table.points_read += samples.points_read.iter().sum::<u64>();
            table.points_generated += samples.values.len() as u64;
            let failed = samples.status.contains(DimFlags::FAILED);
            let column = match &mut grouping {
                Some(grouping) => {
                    if !failed {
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
                                stats,
                            },
                        );
                        // totals over different dimensions are of magnitudes
                        stats.make_positive();
                        table.totals.merge(&stats);
                    }
                    grouping.slot(i)
                }
                None => {
                    if let Some(column) = table.columns.get_mut(i) {
                        column.flags = flags;
                        column.stored = stats;
                    }
                    for (row, ((&value, &anomaly), &marks)) in samples
                        .values
                        .iter()
                        .zip(&samples.anomaly)
                        .zip(&samples.flags)
                        .enumerate()
                    {
                        let cell = row * width + i;
                        if let (Some(v), Some(a), Some(f)) = (
                            table.values.get_mut(cell),
                            table.anomaly.get_mut(cell),
                            table.flags.get_mut(cell),
                        ) {
                            (*v, *a, *f) = (value, anomaly, marks);
                        }
                    }
                    table.min = table.min.min(samples.min);
                    table.max = table.max.max(samples.max);
                    Some(i)
                }
            };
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

    let any_queried = reports.iter().any(|r| r.flags.contains(DimFlags::QUERIED));
    // As C: a v1 answer does not learn what the query found to be nonzero, only what naming a dimension preset,
    // so `nonzero` is dropped there unless dimensions were named.
    let any_nonzero = reports.iter().any(|r| {
        r.flags.contains(DimFlags::QUERIED)
            && match grouping {
                Some(_) => r.flags.contains(DimFlags::NONZERO),
                None => r.role == Role::Named,
            }
    });
    if any_queried && !any_nonzero {
        table.options.remove(Options::NONZERO);
    }

    if let Some(mut grouping) = grouping {
        let raw = table.options.contains(Options::RAW);
        let mut grid = grouping.finish_passes(&members, raw);
        let passes = table.group_by.clone().ok_or(QueryError::Internal)?;
        let (min, max) = group::finish(
            &mut grid,
            &group::Finish {
                passes: &passes,
                raw,
            },
            units,
        );
        (table.min, table.max) = (min, max);
        table.label_keys = std::mem::take(&mut grouping.label_keys);
        table.columns = grid.columns;
        table.values = grid.values;
        table.anomaly = grid.anomaly;
        table.flags = grid.flags;
        table.counts = grid.counts;
        table.hidden = grid.hidden;

        // the newest rows may still be missing the slowest collectors
        let newest = members
            .iter()
            .map(|m| Seconds::from(m.input.instance.update_every))
            .max()
            .unwrap_or(0)
            * 2;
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
            && let Some((rows, after)) = group::trim(&table, expected_after)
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
    }

    if table.options.contains(Options::PERCENTAGE) && !table.options.contains(Options::RAW) {
        group::percentage_of_total(&mut table);
    }

    // the report of the excluded ones, in the order of the input
    let excluded = candidates
        .iter()
        .filter(|c| c.input.role == Role::Excluded)
        .map(|c| MetricReport {
            input: c.index,
            role: Role::Excluded,
            flags: DimFlags::empty(),
            stats: Stats::default(),
            column: None,
            plan: Default::default(),
            duration: Duration::ZERO,
        });
    reports.extend(excluded);
    reports.sort_by_key(|r| r.input);
    table.summary = summary::build(metrics, &reports);
    table.metrics = reports;
    limit::apply(&mut table, request.cardinality_limit, control)?;
    stopped(control)?;
    Ok(table)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::testing::{START, inputs};

    #[test]
    fn what_the_threads_hold_does_not_grow_with_the_metrics() {
        const METRICS: usize = 300;
        const ROWS: usize = 1 << 16;
        const THREADS: usize = 8;
        let seconds = ROWS as Seconds;
        let opened = Arc::new(AtomicUsize::new(0));
        let inputs = inputs(METRICS, seconds, &opened);
        let candidates: Vec<Candidate> = inputs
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
            .collect();
        let candidates: Vec<&Candidate> = candidates.iter().collect();
        let request = Request::new(START, START + seconds, 0, START + seconds + 100);
        let database = Database {
            first: START + 1,
            last: START + seconds,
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
        assert!(window.points >= ROWS);
        let settings = Settings::new(
            window,
            request.grouping,
            request.options,
            None,
            request.priority,
            0,
        );
        let aggregator = aggregator(request.grouping, "", &request.smoothing, &window);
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
        // and the cursors opened ahead, which hold no rows yet
        let limit = IN_FLIGHT / ROWS + THREADS * LOOKAHEAD;
        assert!(most <= limit, "{most} metrics in flight, at most {limit}");
    }

    #[test]
    fn queries_share_the_threads_that_there_are() {
        let budget = Budget(AtomicUsize::new(0));
        let first = budget.take(6, 8).unwrap();
        assert_eq!(first.threads, 6);
        let second = budget.take(6, 8).unwrap();
        assert_eq!(second.threads, 2);
        // and the next one runs on its own thread
        assert!(budget.take(6, 8).is_none());
        drop(first);
        assert_eq!(budget.take(16, 8).map(|grant| grant.threads), Some(6));
        drop(second);
        assert_eq!(budget.0.load(Ordering::Relaxed), 0);
        assert!(budget.take(1, 8).is_none());
    }

    #[test]
    fn usual_queries_keep_their_threads() {
        assert_eq!(share(5000, 600, 16), (16, CHUNK));
        assert_eq!(share(100, 600, 16), (4, CHUNK));
    }
}
