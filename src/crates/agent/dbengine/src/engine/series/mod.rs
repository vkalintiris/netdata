// SPDX-License-Identifier: GPL-3.0-or-later
//! The samples of one metric over all tiers, for readers that need every stored sample: PromQL and its alerts.
//!
//! A [`Series`] is a plan: which tier serves which part of the range. A [`SeriesReader`] gives the pages and slots of each
//! part, forward and again. Unlike the queries of a tier, it never leaves out what it cannot read: it fails.

mod group;
mod plan;
mod reader;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use nd_base::{Seconds, StorageNumber};

pub use group::ReadGroup;
pub use plan::Span;
#[cfg(test)]
use reader::Cancelled;
pub use reader::{
    Counter, Found, ReaderOptions, ReaderWork, SeriesReader, Slot, SlotError, SlotState, Stretch,
};

use super::error::{ReadCause, ReadError};
use super::file::{PageRef, Place};
use super::live::{MetricRef, PageData};
use super::query::{After, Part, choose};
use crate::page::{Cursor, Page, PageType};
use plan::{Stored, coarsen, finest, reserve_boundaries};

/// What to open a series for. All times are seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeriesRequest {
    pub first: Seconds,
    /// Included.
    pub last: Seconds,
    /// The metric is a counter: its samples are what was counted since the start, not rates.
    pub counter: bool,
    /// The only tier to read. `None` reads the finest data that is there, and older data from coarser tiers.
    pub tier: Option<usize>,
    /// Coarser samples than the finest ones are enough.
    pub resolution: Option<Resolution>,
}

/// How coarse the samples may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolution {
    /// The largest distance of two samples. The coarsest tier that keeps to it and has the data is read. When there is none,
    /// the series is opened as without a `Resolution`.
    pub max_cadence: u32,
    /// The time of the last sample that is needed. A coarse tier gets its samples late, so it can lack the newest ones.
    pub needed: Seconds,
    /// Finer tiers serve what the coarse one does not have yet at the end.
    pub fine_tail: bool,
}

/// A copy of the samples of a host that has its finest tier in memory.
#[derive(Clone, Debug)]
pub struct MemorySamples {
    first: Seconds,
    last: Seconds,
    update_every: u32,
    pages: Arc<[PageRef]>,
}

impl MemorySamples {
    /// Only says which seconds a host has in memory: enough to see the spans of a series, and nothing to read.
    pub fn presence(first: Seconds, last: Seconds, update_every: u32) -> Self {
        Self {
            first,
            last,
            update_every: update_every.max(1),
            pages: Arc::default(),
        }
    }

    /// The first sample is at `first`, the others follow every `update_every` seconds. For a counter, `counter` is where it
    /// stood before the first sample. `None` without samples.
    pub fn new(
        first: Seconds,
        update_every: u32,
        samples: &[StorageNumber],
        counter: Option<f64>,
    ) -> Option<Self> {
        const SLOTS: usize = 1000;
        let update_every = update_every.max(1);
        let step = Seconds::from(update_every);
        let kind = PageType::Array32.for_counter(counter.is_some());
        let mut anchor = counter.unwrap_or(0.0);
        let mut pages = Vec::with_capacity(samples.len().div_ceil(SLOTS));
        let mut start = first;
        for part in samples.chunks(SLOTS) {
            let mut bytes = Vec::with_capacity(8 + part.len() * 4);
            if counter.is_some() {
                bytes.extend_from_slice(&anchor.to_le_bytes());
            }
            bytes.extend(part.iter().flat_map(|number| number.0.to_le_bytes()));
            let page = Page::from_disk(kind, &bytes)?;
            if counter.is_some() {
                let end = Cursor::new(&page, part.len() as u32, update_every);
                anchor = end.counter().unwrap_or(f64::NAN);
            }
            let end = start + (part.len() as Seconds - 1) * step;
            let data = PageData {
                start,
                end,
                update_every,
                entries: part.len() as u32,
                page: Arc::new(page),
            };
            pages.push(PageRef::in_memory(data, pages.len() as u64));
            start = end + step;
        }
        Some(Self {
            first,
            last: pages.last()?.end,
            update_every,
            pages: pages.into(),
        })
    }
}

/// Where the samples of a tier are.
enum Source {
    Stored(MetricRef),
    Memory(MemorySamples),
}

/// The samples of a metric in a range of time.
///
/// It does not keep the samples: when rotation deletes some that a reader still needs, its next read fails with
/// [`ReadCause::Expired`]. So hold it for one request. A clone is the same series.
#[derive(Clone)]
pub struct Series(Arc<Inner>);

struct Inner {
    sources: Vec<Option<Source>>,
    spans: Vec<Span>,
    counter: bool,
}

impl Series {
    pub(super) fn open(
        metrics: Vec<Option<MetricRef>>,
        request: &SeriesRequest,
        finest_samples: Option<MemorySamples>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Self>, ReadError> {
        // nothing is stored at 0 or before
        let (first, last) = (request.first.max(1), request.last);
        if first > last {
            return Ok(None);
        }
        let mut sources: Vec<_> = metrics
            .into_iter()
            .map(|metric| metric.map(Source::Stored))
            .collect();
        if let (Some(samples), Some(finest)) = (finest_samples, sources.first_mut()) {
            *finest = Some(Source::Memory(samples));
        }
        for (tier, source) in sources.iter_mut().enumerate() {
            if request.tier.is_some_and(|asked| asked != tier) {
                *source = None;
            }
        }
        // The finest first: whatever moves on to a coarser tier in the meantime is then seen there.
        let stored: Vec<_> = sources
            .iter()
            .map(|source| match source.as_ref()? {
                Source::Memory(samples) => Some(Stored {
                    first: samples.first,
                    last: samples.last,
                    cadence: samples.update_every,
                }),
                Source::Stored(metric) => {
                    let retention = metric.retention()?;
                    Some(Stored {
                        first: retention.first,
                        last: retention.last,
                        cadence: metric.state().update_every.max(1),
                    })
                }
            })
            .collect();

        let spans = finest(&stored, first, last);
        if spans.is_empty() {
            return Ok(None);
        }
        let mut series = Inner {
            sources,
            spans,
            counter: request.counter,
        };
        if let Some(resolution) = request.resolution {
            let chosen = coarsen(
                &stored,
                &series.spans,
                resolution.max_cadence,
                resolution.needed,
                resolution.fine_tail,
            );
            if let Some((spans, coarse)) = chosen
                && let Some(span) = spans.get(coarse)
                && series.has_cadence(span, span.last, None, cancelled)?
            {
                series.spans = spans;
            }
        }
        if series.counter {
            reserve_boundaries(&stored, &mut series.spans);
            for i in 1..series.spans.len() {
                let (end, recent) = (series.spans[i - 1].reach(), series.spans[i]);
                // when the finer tier changes its frequency there, the cut could be inside of one of its samples
                if series.spans[i - 1].boundary != 0
                    && !series.has_cadence(&recent, end, Some(end), cancelled)?
                {
                    series.spans[i - 1].boundary = 0;
                }
            }
        }
        Ok(Some(Self(Arc::new(series))))
    }

    /// The samples of a host that has nothing on disk. It needs no engine. `None`: there is no data in this range.
    pub fn from_memory(
        samples: MemorySamples,
        request: &SeriesRequest,
    ) -> Result<Option<Self>, ReadError> {
        Self::open(vec![None], request, Some(samples), &|| false)
    }

    /// The parts of the range that have data, in time order.
    pub fn spans(&self) -> &[Span] {
        &self.0.spans
    }

    /// Reads from the start. The readers of a group help each other.
    pub fn reader(&self, group: &ReadGroup, options: ReaderOptions) -> SeriesReader {
        SeriesReader::new(self.clone(), group, options)
    }
}

impl Inner {
    fn source(&self, tier: usize) -> Option<&Source> {
        self.sources.get(tier)?.as_ref()
    }

    fn metric(&self, tier: usize) -> Option<&MetricRef> {
        match self.source(tier)? {
            Source::Stored(metric) => Some(metric),
            Source::Memory(_) => None,
        }
    }

    /// The pages of a tier that serve `first..=last`. Rotation since the series was planned makes it fail, not leave a hole.
    /// With `goes_on` the last page is served to its end, so another one can follow inside of it.
    fn pages(
        &self,
        tier: usize,
        first: Seconds,
        last: Seconds,
        goes_on: bool,
    ) -> Result<Vec<Part>, ReadError> {
        let pages = match self.source(tier) {
            None => Vec::new(),
            Some(Source::Memory(samples)) => samples
                .pages
                .iter()
                .filter(|page| page.end >= first && page.start <= last)
                .cloned()
                .collect(),
            Some(Source::Stored(metric)) => {
                let find = |last| metric.tier.pages(&metric.entry, first, last);
                let (mut pages, mut error) = find(last);
                let end = pages.iter().map(|page| page.end).max().unwrap_or(0);
                if goes_on && end > last {
                    (pages, error) = find(end);
                }
                // the retention is raised before files go, so it is looked at after them
                let retention = metric.retention();
                let cadence = metric.state().update_every.max(1);
                if retention.is_none_or(|r| r.first > first) {
                    return Err(ReadError::new(ReadCause::Expired, tier));
                }
                // a page with one sample does not know it
                for page in pages.iter_mut().filter(|page| page.update_every == 0) {
                    page.update_every = cadence;
                }
                if let Some(error) = error {
                    return Err(error);
                }
                pages
            }
        };
        Ok(choose(pages, first, last, After::Second))
    }

    /// Whether all pages from the start of a span up to `last` have its cadence, and one has a sample at `endpoint`.
    fn has_cadence(
        &self,
        span: &Span,
        last: Seconds,
        endpoint: Option<Seconds>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, ReadError> {
        let mut first = span.first;
        let (mut seen, mut reached) = (false, endpoint.is_none());
        while first <= last {
            if cancelled() {
                return Err(ReadError::new(ReadCause::Cancelled, span.tier));
            }
            let end = last.min(first + chunk(span.cadence));
            for Part { page, .. } in self.pages(span.tier, first, end, false)? {
                if page.update_every != span.cadence {
                    return Ok(false);
                }
                seen = true;
                reached |= endpoint.is_some_and(|time| {
                    (page.start..=page.end).contains(&time)
                        && (time - page.start) % Seconds::from(span.cadence) == 0
                });
            }
            first = end + 1;
        }
        Ok(seen && reached)
    }
}

/// The seconds whose pages are looked up together: about 64 pages of tier 0.
fn chunk(cadence: u32) -> Seconds {
    Seconds::from(cadence) * 65_536
}

fn is_retired(page: &PageRef) -> bool {
    matches!(&page.place, Place::Disk { file, .. } if file.is_retired())
}
