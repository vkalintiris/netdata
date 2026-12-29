// SPDX-License-Identifier: GPL-3.0-or-later
//! From the selected metrics to the table. C: `rrd2rrdr()` and the start of `query_target_create()`.

use std::{
    collections::VecDeque,
    sync::{Arc, atomic::Ordering, mpsc},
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

/// Metrics a thread takes at a time; their results travel together, which costs fewer wake-ups.
const CHUNK: usize = 32;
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

/// The units the request replaces those of the metrics with.
fn replaced_units(request: &Request, percentage_of_group: bool) -> Option<&'static str> {
    let percentage =
        request.options.contains(Options::PERCENTAGE) && !request.options.contains(Options::RAW);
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

/// Runs the metrics of one thread: the chunks `first`, `first + step` and so on.
struct Worker<'a, 'c> {
    settings: Settings,
    candidates: &'c [&'c Candidate<'a>],
    control: &'c Control<'c>,
    aggregator: Aggregator,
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
            .chunks(CHUNK)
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
    let worker = || Worker {
        settings,
        candidates,
        control,
        aggregator: aggregator.clone(),
    };
    let chunks = candidates.len().div_ceil(CHUNK);
    let threads = control.threads.min(chunks);
    if candidates.len() < PARALLEL_FROM || threads < 2 {
        let mut next = 0;
        return worker().work(0, 1, |samples, duration| {
            consume(next, samples, duration);
            next += 1;
            Ok(())
        });
    }
    std::thread::scope(|scope| {
        let receivers: Vec<_> = (0..threads)
            .map(|first| {
                // the bound keeps the results that wait for their turn few
                let (send, receive) = mpsc::sync_channel(2);
                // the buffers come back: allocating them on one thread and freeing on another does not scale
                let (give_back, returned) = mpsc::channel::<Vec<(Samples, Duration)>>();
                let worker = worker();
                scope.spawn(move || {
                    let mut batch = Vec::with_capacity(CHUNK);
                    // every chunk is full but the last one of the query
                    let total = worker.candidates.len();
                    let mut left = (first..chunks)
                        .step_by(threads)
                        .map(|chunk| CHUNK.min(total - chunk * CHUNK));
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
                        send.send(Ok(std::mem::replace(&mut batch, Vec::with_capacity(CHUNK))))
                            .map_err(|_| QueryError::Cancelled)
                    });
                    if let Err(error) = result {
                        // nobody listens when the query already failed
                        let _ = send.send(Err(error));
                    }
                });
                (receive, give_back)
            })
            .collect();
        let mut i = 0;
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
    })
}

/// Answers a data query. `metrics` are the selected dimensions, with those the selection left out as
/// [`Role::Excluded`].
pub fn execute(
    request: &Request,
    metrics: &[MetricInput],
    control: &Control,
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
                let lower =
                    |a: Seconds, b: Seconds| if a == 0 || (b != 0 && b < a) { b } else { a };
                stats.update_every = lower(stats.update_every, data.update_every);
                stats.first = lower(stats.first, data.first);
                stats.last = stats.last.max(data.last);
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
        replaced: replaced_units(request, has_percentage),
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
        Some(passes) => Some(
            Grouping::new(
                passes.clone(),
                &group::Setup {
                    members: &members,
                    options,
                    units,
                    points: window.points,
                    max_cells: control.max_cells,
                },
            )
            .filter(|_| fits(1))
            .ok_or(QueryError::TooLarge)?,
        ),
        None => None,
    };

    let mut table = Table {
        window,
        options,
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
    run_all(
        settings,
        &aggregator,
        &queried,
        control,
        |i, samples, duration| {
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
    let any_nonzero = reports
        .iter()
        .any(|r| r.flags.contains(DimFlags::QUERIED | DimFlags::NONZERO));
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
    limit::apply(&mut table, request.cardinality_limit);
    stopped(control)?;
    Ok(table)
}
