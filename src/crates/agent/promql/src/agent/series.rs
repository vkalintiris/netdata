// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-promql/src/agent/series.rs at 5e09cda807.
//! One series of a selection, and its samples as the engine reads them.
use super::{errors, labels, selection::Dimension, store::Query};
use crate::{
    catalogue::{Catalogue, Host, Metric as _, MetricInfo},
    storage::{
        self as stored, CursorError, CursorOptions, Next, PageStore, Resolution, Sample,
        SeriesRequest,
    },
};
use netdata_promql_engine::storage::{
    self, Control, CursorNext, LabelRef, Row, SampleRef, StorageError, TierPlan, TimeBounds,
    VectorCursor,
};
use std::rc::Rc;

/// Whether `bounds` has a full second after 1970. All stored samples are at full seconds.
pub(super) fn has_seconds(bounds: TimeBounds) -> bool {
    let last = bounds.end_ms.div_euclid(1000);
    last > 0 && bounds.start_ms <= last * 1000
}

/// None when the plan does not allow coarser samples for this kind of metric.
pub(super) fn resolution(plan: &TierPlan, counter: bool) -> Option<Resolution> {
    let max_cadence_s = u32::try_from(plan.coarsest_ms / 1000).unwrap_or(u32::MAX);
    let fits = max_cadence_s > 0 && (!plan.counter || counter) && (!plan.average || !counter);
    fits.then_some(Resolution {
        max_cadence_s,
        last_ms: plan.last_evaluation_ms,
        fine_tail: !plan.counter && !plan.average,
    })
}

/// A dimension of a chart under one of its two names.
pub struct Series<'a, C: Catalogue, P: PageStore> {
    pub(super) query: &'a Query<'a, C, P>,
    pub(super) names: Rc<labels::Names<C>>,
    pub(super) is_alias: bool,
    pub(super) dimension: Rc<Dimension<C, P>>,
}

impl<'a, C: Catalogue, P: PageStore> Series<'a, C, P> {
    fn name(&self) -> &[u8] {
        let alias = self.is_alias.then(|| self.names.alias()).flatten();
        alias.unwrap_or_else(|| self.names.exact())
    }

    /// The same series under the name that Prometheus accepts.
    pub(super) fn alias(&self) -> Self {
        Self {
            query: self.query,
            names: self.names.clone(),
            is_alias: true,
            dimension: self.dimension.clone(),
        }
    }
}

impl<C: Catalogue, P: PageStore> storage::Series for Series<'_, C, P> {
    type Vector<'a>
        = Cursor<'a, C, P>
    where
        Self: 'a;

    fn label_count(&self) -> usize {
        let chart = self.dimension.chart.as_ref();
        // Without a chart, a series has only the names.
        chart.map_or(2, |chart| chart.labels.count())
    }

    fn label(&self, index: usize) -> LabelRef<'_> {
        if let Some(chart) = &self.dimension.chart {
            let dimension = (self.dimension.metric.id(), self.dimension.name.as_bytes());
            return chart.labels.get(index, self.name(), dimension);
        }
        [
            LabelRef {
                name: labels::NAME,
                value: self.name(),
            },
            LabelRef {
                name: labels::CONTEXT,
                value: self.names.exact(),
            },
        ][index]
    }

    fn vector_cursor(
        &self,
        bounds: TimeBounds,
        _: &Control,
    ) -> Result<Cursor<'_, C, P>, StorageError> {
        let query = self.query;
        errors::check(&query.stop)?;
        let options = CursorOptions {
            start_ms: bounds.start_ms,
            end_ms: bounds.end_ms,
            pin_window: query.store.pin_window,
            absolute: query.reading.absolute,
        };
        query.count(|usage| &mut usage.cursors_opened);
        Ok(Cursor {
            query,
            samples: self.dimension.data.cursor(&query.group, options),
        })
    }
}

impl<C: Catalogue, P: PageStore> Query<'_, C, P> {
    /// The stored data of a metric in the time of the query. None when there is none.
    pub(super) fn open(
        &self,
        host: &C::Host,
        metric: &MetricInfo,
    ) -> Result<Option<stored::Series<P>>, StorageError> {
        let counter = metric.counter;
        let request = SeriesRequest {
            start_ms: self.bounds.start_ms,
            end_ms: self.bounds.end_ms,
            counter,
            tier: self.reading.tier,
            resolution: self.plan.get().and_then(|plan| resolution(&plan, counter)),
            settled_s: metric.settled_s,
            only_presence: self.reading.only_labels,
        };
        stored::Series::open(
            self.store.pages,
            host.guid(),
            metric.uuid,
            &request,
            &self.stop,
        )
        .map_err(|error| errors::read(error, &self.stop))
    }
}

pub struct Cursor<'a, C: Catalogue, P: PageStore> {
    query: &'a Query<'a, C, P>,
    samples: stored::Cursor<P>,
}

/// The sample as the engine wants it. A gap is a stale marker.
#[inline(always)]
fn point(sample: Sample) -> CursorNext<'static> {
    CursorNext::Point(match sample.value {
        Some(value) => SampleRef::float(sample.time_ms, value),
        None => SampleRef::stale(sample.time_ms),
    })
}

impl<C: Catalogue, P: PageStore> Cursor<'_, C, P> {
    #[inline(always)]
    fn answer(&self, next: Result<Next, CursorError>) -> Result<CursorNext<'static>, StorageError> {
        match next {
            Ok(Next::Sample(sample)) => Ok(point(sample)),
            Ok(Next::Later) => Ok(CursorNext::BeforeNext),
            Ok(Next::End) => Ok(CursorNext::End),
            Err(error) => Err(self.failure(error)),
        }
    }

    #[cold]
    fn failure(&self, error: CursorError) -> StorageError {
        errors::cursor(error, self.samples.error(), &self.query.stop)
    }

    /// The next sample for a caller that reads nothing again. It gives up what it passes, and passes the gaps before
    /// `until_ms`, which change nothing for such a caller.
    fn next_releasing(
        &mut self,
        until_ms: i64,
        row: &Row,
    ) -> Result<CursorNext<'static>, StorageError> {
        let stop = &self.query.stop;
        loop {
            let next = self.samples.next_releasing(until_ms, stop);
            let Ok(Next::Sample(sample)) = next else {
                return self.answer(next);
            };
            let released = self.samples.is_window_empty();
            if released {
                row.set_released(sample.time_ms);
            }
            if sample.value.is_some() || sample.time_ms >= until_ms {
                return Ok(point(sample));
            }
            if !released {
                self.samples
                    .release(sample.time_ms + 1, stop)
                    .map_err(|error| self.failure(error))?;
                row.set_released(sample.time_ms);
            }
        }
    }
}

impl<C: Catalogue, P: PageStore> VectorCursor for Cursor<'_, C, P> {
    #[inline]
    fn next(&mut self, until_ms: i64, row: &mut Row) -> Result<CursorNext<'_>, StorageError> {
        if row.is_releasing() {
            return self.next_releasing(until_ms, row);
        }
        let next = self.samples.next(until_ms, &self.query.stop);
        self.answer(next)
    }

    fn release(&mut self, from_ms: i64, _: &mut Row) -> Result<(), StorageError> {
        let result = self.samples.release(from_ms, &self.query.stop);
        result.map_err(|error| self.failure(error))
    }

    fn window(&mut self, first_ms: i64, _: &mut Row) -> Result<(), StorageError> {
        let result = self.samples.replay(first_ms, &self.query.stop);
        result.map_err(|error| self.failure(error))
    }

    #[inline]
    fn window_next(&mut self, until_ms: i64, _: &mut Row) -> Result<CursorNext<'_>, StorageError> {
        let next = self.samples.replay_next(until_ms, &self.query.stop);
        self.answer(next)
    }
}

impl<C: Catalogue, P: PageStore> Drop for Cursor<'_, C, P> {
    fn drop(&mut self) {
        if self.query.reading.count_selection {
            self.query.store.usage.add_cursor(&self.samples.usage());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_range_needs_a_full_second_after_1970() {
        for (start_ms, end_ms, expected) in [
            (1000, 1000, true),
            (1001, 2000, true),
            (1001, 1999, false),
            (2000, 1000, false),
            (0, 999, false),
            (0, 1000, true),
            (-5000, 5999, true),
            (i64::MIN, -1, false),
            (i64::MIN, i64::MAX, true),
            (i64::MAX, i64::MAX, false),
        ] {
            let bounds = TimeBounds { start_ms, end_ms };
            assert_eq!(has_seconds(bounds), expected, "{bounds:?}");
        }
    }

    #[test]
    fn a_plan_allows_coarse_samples_for_the_metrics_that_it_is_made_for() {
        let of = |coarsest_ms, counter, average, metric| {
            let plan = TierPlan {
                coarsest_ms,
                last_evaluation_ms: 9999,
                counter,
                average,
            };
            let resolution = resolution(&plan, metric)?;
            assert_eq!(resolution.last_ms, 9999);
            Some((resolution.max_cadence_s, resolution.fine_tail))
        };
        let (gauge, counter) = (false, true);
        for metric in [gauge, counter] {
            assert_eq!(of(61_999, false, false, metric), Some((61, true)));
            assert_eq!(of(999, false, false, metric), None);
            assert_eq!(of(i64::MAX, false, false, metric), Some((u32::MAX, true)));
        }
        assert_eq!(of(60_000, true, false, counter), Some((60, false)));
        assert_eq!(of(60_000, true, false, gauge), None);
        assert_eq!(of(60_000, false, true, gauge), Some((60, false)));
        assert_eq!(of(60_000, false, true, counter), None);
    }
}
