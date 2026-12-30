// SPDX-License-Identifier: GPL-3.0-or-later
//! From the selected metrics to their scores. C: `web_api_v12_weights()` and the functions of each
//! method.
//!
//! Every value comes from [`nd_query::execute`], one row per window (more for `ks2`). Metrics collected
//! at the same interval have the same rows, so they are queried together in jobs that threads take in
//! turn.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use nd_base::{STORAGE_TIERS, Seconds};
use nd_query::{
    Control, DimFlags, MetricInput, Options, QueryError, Request as Query, Role, Table,
    TimeGrouping, Timeframe, ValueFlags, execute,
};

use crate::ks2::Samples;
use crate::request::{Error, Method, Request, Span, Windows};
use crate::result::{Statistics, Weight, Weights, spread};

/// The most rows times metrics of one job, which bounds the memory of a thread's queries.
const CELLS: usize = 100_000;
const MAX_JOB: usize = 128;

/// A score before the scores are compared with each other.
struct Found {
    weight: Weight,
    /// The value is a share of samples, not a ratio to the baseline.
    share: bool,
    /// False for a metric that only adds to the total of a percentage.
    scored: bool,
}

/// What one thread makes.
#[derive(Default)]
struct Worker {
    found: Vec<Found>,
    statistics: Statistics,
    samples: Samples,
}

/// One query of one job: its table, and the time each metric of the job took.
struct Answer {
    table: Table,
    durations: Vec<Duration>,
}

impl Answer {
    /// The column of each metric of the job, `None` for those without data in the window.
    fn columns(&self) -> Vec<Option<usize>> {
        let mut columns = vec![None; self.durations.len()];
        for (column, c) in self.table.columns.iter().enumerate() {
            if let Some(slot) = c.source.and_then(|s| columns.get_mut(s)) {
                *slot = Some(column);
            }
        }
        columns
    }

    fn duration(&self, metric: usize) -> Duration {
        self.durations.get(metric).copied().unwrap_or_default()
    }

    /// Whether the column has a value to show.
    fn shown(&self, column: usize) -> Option<DimFlags> {
        let flags = self.table.columns.get(column)?.flags;
        (flags.contains(DimFlags::QUERIED) && !flags.contains(DimFlags::HIDDEN)).then_some(flags)
    }

    /// The value of a one row query, NaN without data. C: `rrdmetric2value()`.
    fn value(&self, column: Option<usize>) -> f64 {
        let Some(column) = column.filter(|&c| self.shown(c).is_some()) else {
            return f64::NAN;
        };
        let row = self.table.rows.saturating_sub(1);
        if self.table.rows == 0 || self.table.flags(row, column).contains(ValueFlags::EMPTY) {
            return f64::NAN;
        }
        let value = self.table.value(row, column);
        if !value.is_finite() && self.table.options.contains(Options::NULL2ZERO) {
            0.0
        } else {
            value
        }
    }

    fn stored(&self, column: Option<usize>) -> nd_query::Stats {
        column
            .and_then(|c| self.table.columns.get(c))
            .map(|c| c.stored)
            .unwrap_or_default()
    }
}

struct Engine<'a> {
    request: &'a Request,
    windows: Windows,
    metrics: &'a [MetricInput],
    control: Control<'a>,
    /// The options every query has.
    options: Options,
    /// See [`Query::shortest_update_every`].
    shortest_update_every: Option<Seconds>,
}

impl Engine<'_> {
    fn query(&self, span: Span, points: usize) -> Query {
        let mut query = Query::new(span.after, span.before, points, self.request.now);
        query.options = self.options;
        query.grouping = self.request.grouping;
        query
            .grouping_options
            .clone_from(&self.request.grouping_options);
        query.smoothing = self.request.smoothing;
        query.tier = self.request.tier;
        query.priority = self.request.priority;
        query.shortest_update_every = self.shortest_update_every;
        query
    }

    fn ask(
        &self,
        query: &Query,
        metrics: &[MetricInput],
        statistics: &mut Statistics,
    ) -> Result<Answer, QueryError> {
        let table = execute(query, metrics, &self.control)?;
        statistics.db_queries += metrics.len() as u64;
        statistics.result_points += table.points_generated;
        statistics.db_points += table.points_read;
        for (sum, tier) in statistics
            .db_points_per_tier
            .iter_mut()
            .zip(&table.db.tiers)
        {
            *sum += tier.points;
        }
        let mut durations = vec![Duration::ZERO; metrics.len()];
        for report in &table.metrics {
            if let Some(slot) = durations.get_mut(report.input) {
                *slot = report.duration;
            }
        }
        Ok(Answer { table, durations })
    }

    /// The value of a metric that is queried alone: all of itself, so 100, when shares are asked and it is not
    /// zero.
    fn alone(&self, value: f64) -> f64 {
        let whole = self.request.shares() && !self.request.together();
        if whole && value.is_finite() && value != 0.0 {
            100.0
        } else {
            value
        }
    }

    fn scored(&self, metric: usize) -> bool {
        self.metrics
            .get(metric)
            .is_some_and(|m| self.request.scores(m.role))
    }

    /// Keeps a score. Scores that are not numbers, and zero ones under `nonzero`, are dropped.
    #[allow(clippy::too_many_arguments)]
    fn register(
        &self,
        worker: &mut Worker,
        metric: usize,
        value: f64,
        share: bool,
        highlighted: nd_query::Stats,
        baseline: nd_query::Stats,
        duration: Duration,
    ) {
        let value = value.abs();
        let scored = self.scored(metric);
        // under `nonzero` a zero is neither shown nor part of a total
        if !value.is_finite() || (value == 0.0 && self.request.options.contains(Options::NONZERO)) {
            return;
        }
        worker.found.push(Found {
            weight: Weight {
                metric,
                value,
                highlighted,
                baseline,
                duration,
                selected: true,
                instance_selected: true,
                context_selected: true,
                node_selected: true,
            },
            share,
            scored,
        });
    }

    /// The `value` and `anomaly-rate` methods. C: `rrdset_weights_value()`.
    fn value(
        &self,
        worker: &mut Worker,
        job: &[usize],
        metrics: &[MetricInput],
    ) -> Result<(), QueryError> {
        let query = self.query(self.windows.highlight, 1);
        let answer = self.ask(&query, metrics, &mut worker.statistics)?;
        let anomaly_over_gaps = self.options.contains(Options::ANOMALY_BIT)
            && self.request.grouping == TimeGrouping::Average
            && !self.request.options.contains(Options::DIMS_MIN2MAX)
            && !self.request.shares();
        for ((i, column), (&index, metric)) in answer
            .columns()
            .into_iter()
            .enumerate()
            .zip(job.iter().zip(metrics))
        {
            let mut value = self.alone(answer.value(column));
            let mut stored = answer.stored(column);
            // one query of all metrics has a 0 where there is no data, and totals of nothing
            if self.request.together() {
                if value.is_nan() {
                    value = 0.0;
                }
                if stored.count == 0 {
                    stored.sum = f64::NAN;
                }
            }
            // time without samples had no anomalies, but it is part of the window
            let update_every = i64::from(metric.instance.update_every);
            let seconds = answer.table.window.update_every;
            if anomaly_over_gaps
                && value.is_finite()
                && stored.count > 0
                && update_every > 0
                && seconds > 0
            {
                let expected = seconds as f64 / update_every as f64;
                value = stored.anomaly_count as f64 * 100.0 / expected.max(stored.count as f64);
            }
            self.register(
                worker,
                index,
                value,
                false,
                stored,
                nd_query::Stats::default(),
                answer.duration(i),
            );
        }
        Ok(())
    }

    /// C: `rrdset_metric_correlations_volume()`.
    fn volume(
        &self,
        worker: &mut Worker,
        baseline: Span,
        job: &[usize],
        metrics: &[MetricInput],
    ) -> Result<(), QueryError> {
        let base = self.ask(&self.query(baseline, 1), metrics, &mut worker.statistics)?;
        let high = self.ask(
            &self.query(self.windows.highlight, 1),
            metrics,
            &mut worker.statistics,
        )?;
        let (base_columns, high_columns) = (base.columns(), high.columns());
        let mut countif = self.query(self.windows.highlight, 1);
        countif.grouping = TimeGrouping::PercentageOfSamples;
        for (i, (&index, one)) in job.iter().zip(metrics.chunks(1)).enumerate() {
            let (b, h) = (
                base_columns.get(i).copied().flatten(),
                high_columns.get(i).copied().flatten(),
            );
            if !self.scored(index) {
                continue;
            }
            // a metric may have appeared in the highlighted window
            let average = self.alone(base.value(b));
            let before = if average.is_finite() { average } else { 0.0 };
            let after = self.alone(high.value(h));
            if !after.is_finite() || before == after {
                continue;
            }
            // anomaly rates matter only when they grow
            if self.options.contains(Options::ANOMALY_BIT) && after < before {
                continue;
            }

            let side = if after < before { '<' } else { '>' };
            countif.grouping_options = format!("{side}{before:.7}");
            let count = self.ask(&countif, one, &mut worker.statistics)?;
            let percent = self.alone(count.value(count.columns().first().copied().flatten()));
            let share = percent / 100.0;
            if !share.is_finite() {
                continue;
            }
            let (value, is_share) = if before != 0.0 {
                ((after - before) / before * share, false)
            } else {
                (share, true)
            };
            self.register(
                worker,
                index,
                value,
                is_share,
                high.stored(h),
                base.stored(b),
                base.duration(i) + high.duration(i) + count.duration(0),
            );
        }
        Ok(())
    }

    /// C: `rrdset_metric_correlations_ks2()`.
    fn ks2(
        &self,
        worker: &mut Worker,
        baseline: Span,
        shifts: u32,
        job: &[usize],
        metrics: &[MetricInput],
    ) -> Result<(), QueryError> {
        let query = self.query(self.windows.highlight, self.windows.points);
        let high = self.ask(&query, metrics, &mut worker.statistics)?;
        // a window that is all zeros, or too short, has nothing to compare
        let usable = |answer: &Answer, column: usize| {
            answer.table.rows >= 2
                && answer
                    .shown(column)
                    .is_some_and(|f| f.contains(DimFlags::NONZERO))
        };
        let candidates: Vec<(usize, usize)> = high
            .columns()
            .into_iter()
            .enumerate()
            .filter_map(|(i, column)| Some((i, column.filter(|&c| usable(&high, c))?)))
            .filter(|&(i, _)| job.get(i).is_some_and(|&index| self.scored(index)))
            .collect();
        if candidates.is_empty() {
            return Ok(());
        }
        let again: Vec<MetricInput> = candidates
            .iter()
            .filter_map(|&(i, _)| metrics.get(i).cloned())
            .collect();
        let query = self.query(baseline, high.table.rows << shifts);
        let base = self.ask(&query, &again, &mut worker.statistics)?;
        for (((i, h), b), j) in candidates.into_iter().zip(base.columns()).zip(0..) {
            let Some(b) = b.filter(|&b| usable(&base, b)) else {
                continue;
            };
            let started = Instant::now();
            let probability = worker.samples.probability(
                (0..base.table.rows).map(|row| self.alone(base.table.value(row, b))),
                (0..high.table.rows).map(|row| self.alone(high.table.value(row, h))),
                shifts,
            );
            let (Some(probability), Some(&index)) = (probability, job.get(i)) else {
                continue;
            };
            // larger is to mean more changed
            self.register(
                worker,
                index,
                1.0 - probability,
                false,
                high.stored(Some(h)),
                base.stored(Some(b)),
                high.duration(i) + base.duration(j) + started.elapsed(),
            );
        }
        Ok(())
    }

    fn run(&self, worker: &mut Worker, job: &[usize]) -> Result<(), QueryError> {
        // every metric is queried on its own: the marks of the selection are applied here, not by the query
        let metrics: Vec<MetricInput> = job
            .iter()
            .filter_map(|&i| self.metrics.get(i))
            .map(|m| MetricInput {
                role: Role::Selected,
                ..m.clone()
            })
            .collect();
        match (self.request.method, self.windows.baseline) {
            (Method::Ks2, Some(b)) => self.ks2(worker, b.span, b.shifts, job, &metrics),
            (Method::Volume, Some(b)) => self.volume(worker, b.span, job, &metrics),
            _ => self.value(worker, job, &metrics),
        }
    }

    /// The shortest collection interval of the metrics that C asks by one query and that have data in the window.
    /// The jobs keep slower metrics apart, and each of them has to make the rows of the whole.
    fn shortest(&self) -> Option<Seconds> {
        if !self.request.together() {
            return None;
        }
        let span = self.windows.highlight;
        let window = Timeframe::new(span.after, span.before, self.request.now);
        self.metrics
            .iter()
            .filter(|m| m.role != Role::Excluded)
            .filter(|m| {
                let kept = m.tiers.iter().flatten();
                let kept = kept.filter_map(|t| t.metric.retention());
                let (first, last) = kept.fold((Seconds::MAX, 0), |(first, last), r| {
                    (first.min(r.first), last.max(r.last))
                });
                window.matches(first, last, Seconds::from(m.instance.update_every))
            })
            .map(|m| Seconds::from(m.instance.update_every))
            .filter(|&u| u > 0)
            .min()
    }

    /// The metrics in jobs: those of a job make the same rows.
    fn jobs(&self) -> Vec<Vec<usize>> {
        let rows = self
            .windows
            .baseline
            .map_or(1, |b| match self.request.method {
                Method::Ks2 => self.windows.points << b.shifts,
                _ => 1,
            });
        let size = (CELLS / rows.max(1))
            .clamp(1, MAX_JOB)
            .min((self.control.max_cells / rows.max(1)).max(1));
        let mut jobs: Vec<Vec<usize>> = Vec::new();
        let mut open: HashMap<(u32, Option<u32>), usize> = HashMap::new();
        let read = self
            .metrics
            .iter()
            .enumerate()
            .filter(|(_, m)| self.request.reads(m.role));
        for (index, metric) in read {
            let forced = self.request.tier.filter(|&t| t > 0);
            let key = (
                metric.instance.update_every,
                forced
                    .and_then(|t| metric.tiers.get(t)?.as_ref())
                    .map(|t| t.update_every),
            );
            let place = open.entry(key).or_insert(usize::MAX);
            match jobs.get_mut(*place).filter(|job| job.len() < size) {
                Some(job) => job.push(index),
                None => {
                    *place = jobs.len();
                    jobs.push(vec![index]);
                }
            }
        }
        jobs
    }
}

/// Turns the values of metrics that were queried together into shares of their total. C:
/// `rrd2rrdr_convert_values_to_percentage_of_total()`.
fn share_of_total(found: &mut [Found]) {
    let total: f64 = found.iter().map(|f| f.weight.value).sum();
    let total = if total == 0.0 { 1.0 } else { total };
    for f in found {
        f.weight.value = f.weight.value * 100.0 / total;
    }
}

/// Scores the metrics. Those [`Role::Excluded`] are ignored. A [`Role::Hidden`] one has no score, unless the
/// answer has the raw parts of a percentage. Their order is that of the results: nodes, then contexts,
/// instances and dimensions, as the answers nest them. `progress` counts the metrics done.
pub fn run(
    request: &Request,
    metrics: &[MetricInput],
    control: &Control,
    progress: Option<&AtomicUsize>,
) -> Result<Weights, Error> {
    let started = Instant::now();
    let windows = Windows::new(request)?;
    request
        .grouping
        .check_options(&request.grouping_options)
        .map_err(|_| QueryError::InvalidCondition)?;

    let mut deadline = started + request.timeout();
    if let Some(callers) = control.deadline {
        deadline = deadline.min(callers);
    }
    // natural points; a percentage of one metric alone would be meaningless
    let mut options = request.answer_options() | Options::NATURAL_POINTS;
    options.remove(Options::NONZERO | Options::PERCENTAGE);
    if request.method == Method::Volume {
        options |= Options::ABSOLUTE;
    }
    let mut engine = Engine {
        request,
        windows,
        metrics,
        control: Control {
            deadline: Some(deadline),
            cancelled: control.cancelled,
            max_cells: control.max_cells,
            threads: 1,
        },
        options,
        shortest_update_every: None,
    };
    engine.shortest_update_every = engine.shortest();

    let jobs = engine.jobs();
    let examined = metrics.iter().filter(|m| request.examines(m.role)).count();
    // those that are only counted are done
    let unread = examined - jobs.iter().map(Vec::len).sum::<usize>();
    if let Some(progress) = progress {
        progress.fetch_add(unread, Ordering::Relaxed);
    }
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let work = || -> Result<Worker, QueryError> {
        let mut worker = Worker::default();
        while !failed.load(Ordering::Relaxed) {
            let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) else {
                break;
            };
            if let Err(error) = engine.run(&mut worker, job) {
                failed.store(true, Ordering::Relaxed);
                return Err(error);
            }
            if let Some(progress) = progress {
                progress.fetch_add(job.len(), Ordering::Relaxed);
            }
        }
        Ok(worker)
    };
    let threads = control.threads.min(jobs.len()).max(1);
    // the calling thread works too, and alone when there are no others
    let _busy = (control.threads > 1).then(nd_query::threads::enter);
    let grant = nd_query::threads::take(threads - 1, 1, control.threads);
    let workers: Vec<Result<Worker, QueryError>> = match grant {
        None => vec![work()],
        Some(grant) => std::thread::scope(|scope| {
            let others: Vec<_> = (0..grant.threads())
                .map_while(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok())
                .collect();
            let mine = work();
            others
                .into_iter()
                .map(|t| t.join().unwrap_or(Err(QueryError::Internal)))
                .chain([mine])
                .collect()
        }),
    };

    let mut found = Vec::new();
    let mut statistics = Statistics::default();
    for worker in workers {
        let worker = worker?;
        found.extend(worker.found);
        statistics.db_queries += worker.statistics.db_queries;
        statistics.result_points += worker.statistics.result_points;
        statistics.db_points += worker.statistics.db_points;
        for tier in 0..STORAGE_TIERS {
            statistics.db_points_per_tier[tier] += worker.statistics.db_points_per_tier[tier];
        }
    }
    found.sort_unstable_by_key(|f| f.weight.metric);
    // C asks the database about a hidden dimension before it drops it, once for each window of `volume`, and
    // counts no query for one that is only part of a total
    let windows_asked = if request.method == Method::Volume {
        2
    } else {
        1
    };
    if request.together() {
        let only_total = jobs
            .iter()
            .flatten()
            .filter(|&&i| metrics.get(i).is_some_and(|m| !request.scores(m.role)))
            .count();
        statistics.db_queries = statistics.db_queries.saturating_sub(only_total as u64);
        if request.shares() {
            share_of_total(&mut found);
        }
    } else {
        statistics.db_queries += unread as u64 * windows_asked;
    }
    found.retain(|f| f.scored);

    if request.spreads() {
        let mut scores: Vec<(f64, bool)> =
            found.iter().map(|f| (f.weight.value, f.share)).collect();
        spread(&mut scores);
        for (found, (value, _)) in found.iter_mut().zip(scores) {
            found.weight.value = value;
        }
    }

    let mut weights = Weights {
        method: request.method,
        windows,
        options: request.answer_options(),
        spread: request.spreads(),
        limit: request.limit,
        results: found.into_iter().map(|f| f.weight).collect(),
        examined,
        statistics,
        duration: Duration::ZERO,
    };
    weights.select(metrics);
    weights.duration = started.elapsed();
    Ok(weights)
}
