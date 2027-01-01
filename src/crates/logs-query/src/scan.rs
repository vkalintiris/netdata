// SPDX-License-Identifier: GPL-3.0-or-later
//! Searches, filters, counts and pages the rows of the sources, one row at a time.

use crate::page::{Page, PageRow, RowClock, insert_page_row, page_accepts};
use crate::presentation::Fields;
use crate::run::Control;
use crate::source::{Field, FieldId, FieldRole, LogSource, Source};
use crate::values::{FieldValues, ValueId};
use crate::{
    Direction, Filter, HISTOGRAM_SLOTS, Histogram, MAX_VALUE_LENGTH, PageCounter, Request,
    SearchPattern, UNSET_VALUE, cut_value, first_match,
};
use std::ops::ControlFlow;
use std::time::Duration;

/// The time, the wish to go on and the end of a page are checked once for this many rows.
const ROWS_BETWEEN_CHECKS: u64 = 64;

/// Why a scan ended before the end of its sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    TimedOut,
    Cancelled,
}

/// A row of the page, without its late columns.
pub(crate) struct KeptRow<H> {
    page_time: u64,
    fields: Vec<(FieldId, Vec<u8>)>,
    handle: H,
}

impl<H> PageRow for KeptRow<H> {
    fn page_time(&self) -> u64 {
        self.page_time
    }
}

impl<H> KeptRow<H> {
    pub fn into_parts(self, schema: &[Field]) -> (u64, Fields, H) {
        let mut fields = Fields::new();
        for (FieldId(index), value) in self.fields {
            if let Some(field) = schema.get(index) {
                fields
                    .entry(field.name.to_string())
                    .or_default()
                    .push(value);
            }
        }
        (self.page_time, fields, self.handle)
    }
}

/// A field that has a filter, or whose values are counted.
struct Tracked {
    name: Vec<u8>,
    values: FieldValues,
    /// Its value in the current row.
    current: Option<usize>,
}

/// What a query found so far, in all its sources.
pub(crate) struct Scan<H> {
    request: Request,
    page: Page,
    patterns: Vec<SearchPattern>,
    tracked: Vec<Tracked>,
    /// Which fields of the schema a row keeps. The late ones are made when the page is known.
    kept: Vec<bool>,
    /// The place in `tracked` of each field of the schema.
    places: Vec<Option<usize>>,
    /// Its field, as a place in `tracked`.
    histogram: Option<(usize, Histogram)>,
    /// The values of the current row; kept for its memory.
    ids: Vec<ValueId>,
    counter: PageCounter,
    pub rows: Vec<KeptRow<H>>,
    pub examined: u64,
    pub matched: u64,
    pub newest_usec: u64,
}

impl<H> Scan<H> {
    pub fn new(request: &Request, schema: &[Field]) -> Self {
        let window = (
            request.after_realtime_usec.unwrap_or(0),
            request.before_realtime_usec.unwrap_or(u64::MAX),
        );
        // Every field with a filter is also a facet. A filter without values selects everything.
        let mut tracked: Vec<Tracked> = request
            .facets
            .iter()
            .map(|name| {
                let selected = request
                    .filters
                    .iter()
                    .find(|filter| filter.field == *name && !filter.values.is_empty())
                    .map(|filter| {
                        let values = filter.values.iter();
                        values
                            .map(|value| cut_value(value, MAX_VALUE_LENGTH).to_vec())
                            .collect()
                    });
                Tracked {
                    name: name.clone(),
                    values: FieldValues::new(selected),
                    current: None,
                }
            })
            .collect();
        let histogram_field = request
            .histogram
            .as_ref()
            .filter(|_| request.wants_counts());
        let histogram = histogram_field.map(|field| {
            let field = field.as_bytes();
            let place = tracked.iter().position(|tracked| tracked.name == field);
            let place = place.unwrap_or_else(|| {
                tracked.push(Tracked {
                    name: field.to_vec(),
                    values: FieldValues::new(None),
                    current: None,
                });
                tracked.len() - 1
            });
            (
                place,
                Histogram::new(field, window.0, window.1, HISTOGRAM_SLOTS),
            )
        });
        if request.wants_counts() {
            for tracked in &mut tracked {
                tracked.values.add_selected();
            }
        } else {
            tracked.retain(|tracked| tracked.values.has_filter());
        }
        let places = schema
            .iter()
            .map(|field| {
                let is_field = |tracked: &Tracked| tracked.name == field.name.as_bytes();
                let place = tracked.iter().position(is_field);
                place.filter(|_| field.role == FieldRole::Column)
            })
            .collect();
        let kept = schema
            .iter()
            .map(|field| field.role == FieldRole::Column)
            .collect();
        Self {
            request: request.clone(),
            page: request.page(),
            patterns: request.search.iter().map(|term| term.pattern()).collect(),
            tracked,
            kept,
            places,
            histogram,
            ids: Vec::new(),
            counter: PageCounter::for_request(request),
            rows: Vec::new(),
            examined: 0,
            matched: 0,
            newest_usec: 0,
        }
    }

    /// The rows of the next source.
    pub fn rows<'r, 'c>(
        &'r mut self,
        disorder_usec: u64,
        control: &'r mut Control<'c>,
    ) -> Rows<'r, 'c, H> {
        Rows {
            clock: RowClock::new(
                self.request.direction,
                self.request.after_realtime_usec,
                self.request.before_realtime_usec,
            ),
            scan: self,
            disorder_usec,
            control,
            unchecked: 0,
            stop: None,
        }
    }

    /// True when the page is full, and all rows of the source are past it.
    pub fn is_page_complete_before(&self, source: &Source) -> bool {
        let Some(end) = self.rows.last().map(PageRow::page_time) else {
            return false;
        };
        let slack = source.disorder_usec;
        self.rows.len() >= self.request.limit
            && match self.request.direction {
                Direction::Backward => source
                    .facts
                    .last_usec
                    .is_some_and(|last| last < end.saturating_sub(slack)),
                Direction::Forward => source
                    .facts
                    .first_usec
                    .is_some_and(|first| first > end.saturating_add(slack)),
            }
    }

    pub fn page_counts(&self) -> crate::PageCounts {
        self.counter.counters()
    }

    /// The fields with values past the limits, and how many rows have them.
    pub fn others(&self) -> Vec<(String, u64)> {
        self.tracked
            .iter()
            .map(|tracked| (tracked, tracked.values.rows_of_others()))
            .filter(|(_, rows)| *rows != 0)
            .map(|(tracked, rows)| (String::from_utf8_lossy(&tracked.name).into_owned(), rows))
            .collect()
    }

    /// Exchanges values with the log: it hears of those that were found, and a query that left the
    /// filters to it lists those that it knows.
    pub fn share_values(&mut self, log: &impl LogSource) {
        if !self.request.wants_counts() {
            return;
        }
        for tracked in &mut self.tracked {
            let field = String::from_utf8_lossy(&tracked.name);
            log.found_values(&field, &tracked.values.counted());
            if self.request.slice {
                for value in log.known_values(&field) {
                    tracked.values.find(cut_value(&value, MAX_VALUE_LENGTH));
                }
            }
        }
    }

    fn matches_search(&self, values: &[(FieldId, &[u8])]) -> bool {
        let mut is_found = self.patterns.iter().all(|pattern| pattern.negative);
        for (_, value) in values {
            match first_match(&self.patterns, cut_value(value, MAX_VALUE_LENGTH)) {
                Some(pattern) if pattern.negative => return false,
                Some(_) => is_found = true,
                None => {}
            }
        }
        is_found
    }

    /// Counts a row, and returns true when it passes the filters.
    fn count(&mut self, time_usec: u64, values: &[(FieldId, &[u8])], is_found: bool) -> bool {
        for tracked in &mut self.tracked {
            tracked.current = None;
        }
        // The last value of a repeated field counts.
        for (index, (FieldId(field), _)) in values.iter().enumerate() {
            let place = self.places.get(*field).copied().flatten();
            if let Some(tracked) = place.and_then(|place| self.tracked.get_mut(place)) {
                tracked.current = Some(index);
            }
        }
        let value_of = |tracked: &Tracked| {
            tracked
                .current
                .and_then(|index| values.get(index))
                .map(|(_, value)| cut_value(value, MAX_VALUE_LENGTH))
                .filter(|value| !value.is_empty())
                .unwrap_or(UNSET_VALUE)
        };
        if !self.request.wants_counts() {
            return is_found
                && self
                    .tracked
                    .iter()
                    .all(|tracked| tracked.values.is_selected(value_of(tracked)));
        }

        let slot = self.histogram.as_ref().and_then(|(place, histogram)| {
            let slot = histogram.bucket_index(time_usec)?;
            Some((*place, slot, histogram.buckets.len()))
        });
        let mut ids = std::mem::take(&mut self.ids);
        ids.clear();
        for tracked in &mut self.tracked {
            let value = value_of(tracked);
            ids.push(tracked.values.find(value));
        }
        let is_match = is_found && self.count_values(&ids, slot);
        self.ids = ids;
        is_match
    }

    /// Counts the values of a row that the search found.
    fn count_values(&mut self, ids: &[ValueId], slot: Option<(usize, usize, usize)>) -> bool {
        let mut left_out = ids.iter().enumerate().filter(|(_, id)| !id.is_selected);
        let (first, second) = (left_out.next(), left_out.next());
        match (first, second) {
            (None, _) => {
                for (tracked, id) in self.tracked.iter_mut().zip(ids) {
                    tracked.values.count(*id);
                }
                if let Some((place, slot, slots)) = slot
                    && let (Some(tracked), Some(id)) = (self.tracked.get_mut(place), ids.get(place))
                {
                    tracked.values.count_in_slot(*id, slot, slots);
                }
                true
            }
            // The facet of a field shows what the user would get with another choice in it.
            (Some((place, id)), None) => {
                if let Some(tracked) = self.tracked.get_mut(place) {
                    tracked.values.count(*id);
                }
                false
            }
            _ => false,
        }
    }

    pub fn into_found(mut self) -> (crate::Facets, Option<Histogram>, Vec<KeptRow<H>>) {
        let histogram = self.histogram.take().map(|(place, mut histogram)| {
            if let Some(tracked) = self.tracked.get_mut(place) {
                histogram.values = tracked.values.take_slots();
            }
            histogram
        });
        let facets = self
            .tracked
            .into_iter()
            .map(|tracked| (tracked.name, tracked.values.into_counts()))
            .collect();
        (facets, histogram, self.rows)
    }
}

/// Takes the rows of one source.
pub struct Rows<'r, 'c, H> {
    scan: &'r mut Scan<H>,
    clock: RowClock,
    disorder_usec: u64,
    control: &'r mut Control<'c>,
    unchecked: u64,
    pub(crate) stop: Option<Stop>,
}

impl<H> Rows<'_, '_, H> {
    /// The filters that the log may apply itself, so that it reads fewer rows. Rows that do not pass
    /// them do no harm. There are none when the request also wants the rows that they leave out
    /// counted.
    pub fn filters(&self) -> &[Filter] {
        let request = &self.scan.request;
        if request.slice { &request.filters } else { &[] }
    }

    /// Says how many of the [`LogSource::progress_parts`] of this source are done.
    pub fn set_progress(&mut self, parts: usize) {
        self.control.set_progress(parts);
    }

    /// Adds a row; `handle` is called only when the row is on the page so far. Break means that no
    /// more rows of this source are needed.
    pub fn add(
        &mut self,
        time_usec: u64,
        values: &[(FieldId, &[u8])],
        handle: impl FnOnce() -> H,
    ) -> ControlFlow<()> {
        self.unchecked += 1;
        if self.unchecked >= ROWS_BETWEEN_CHECKS {
            self.check()?;
        }
        let scan = &mut *self.scan;
        let request = &scan.request;
        if !request.window_overlaps(time_usec, time_usec) {
            return ControlFlow::Continue(());
        }
        scan.examined += 1;
        scan.newest_usec = scan.newest_usec.max(time_usec);
        let page_time = self.clock.page_time(time_usec);
        if scan.page.ignores(page_time) {
            return ControlFlow::Continue(());
        }
        let is_found = scan.patterns.is_empty() || scan.matches_search(values);
        if scan.count(time_usec, values, is_found) {
            self.keep(page_time, values, handle);
        }
        // By the rows read, not those that match: a filter may match no more after the page.
        let scan = &*self.scan;
        if scan.request.may_stop_at_full_page()
            && scan.examined.is_multiple_of(ROWS_BETWEEN_CHECKS)
            && scan.counter.is_past_page(page_time, self.disorder_usec)
        {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }

    /// Counts a matching row for the page, and keeps it when it is on it so far.
    fn keep(&mut self, page_time: u64, values: &[(FieldId, &[u8])], handle: impl FnOnce() -> H) {
        let scan = &mut *self.scan;
        scan.matched += 1;
        scan.counter.observe(page_time);
        let (limit, direction) = (scan.request.limit, scan.request.direction);
        if scan.page.contains(page_time) && page_accepts(&scan.rows, limit, direction, page_time) {
            let fields = values
                .iter()
                .filter(|(field, _)| scan.kept.get(field.0) == Some(&true))
                .map(|(field, value)| (*field, cut_value(value, MAX_VALUE_LENGTH).to_vec()))
                .collect();
            let row = KeptRow {
                page_time,
                fields,
                handle: handle(),
            };
            insert_page_row(&mut scan.rows, limit, direction, row);
        }
    }

    /// Break means that the time is up or that nobody waits for the answer. Rows are checked as
    /// they are added; this is for a source that has none for a while.
    pub fn check(&mut self) -> ControlFlow<()> {
        self.unchecked = 0;
        self.control.report_progress();
        if self.control.is_cancelled() {
            self.stop = Some(Stop::Cancelled);
        } else if self.control.time_is_up(Duration::ZERO) {
            self.stop = Some(Stop::TimedOut);
        }
        match self.stop {
            Some(_) => ControlFlow::Break(()),
            None => ControlFlow::Continue(()),
        }
    }
}
