// SPDX-License-Identifier: GPL-3.0-or-later
//! Samples that did not go into their chart. A peer can send thousands of them each second, so they are counted, and
//! only the first one and then a sum each minute are told.

use nd_base::Seconds;
use nd_model::collect::Refused as ByChart;

use crate::Outward;
use crate::session::{Peer, Session};

const SAY_EVERY: Seconds = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    InvalidTime,
    ClockBack,
    ChartRemoved,
    CollectionEnded,
    DimensionGone,
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidTime => "the time of the point is not valid",
            Self::ClockBack => "the clock stepped back",
            Self::ChartRemoved => "the chart was removed",
            Self::CollectionEnded => "the collection of the chart has ended",
            Self::DimensionGone => "the dimension is gone",
        })
    }
}

impl From<ByChart> for Reason {
    fn from(refused: ByChart) -> Self {
        match refused {
            ByChart::Removed => Self::ChartRemoved,
            ByChart::Ended => Self::CollectionEnded,
            ByChart::InvalidTime => Self::InvalidTime,
        }
    }
}

/// How many samples of one connection did not go into their charts, by reason. A sample is one value of one dimension.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Refused {
    pub invalid_time: u64,
    pub clock_back: u64,
    pub chart_removed: u64,
    pub collection_ended: u64,
    pub dimension_gone: u64,
}

impl Refused {
    pub fn total(&self) -> u64 {
        self.invalid_time
            + self.clock_back
            + self.chart_removed
            + self.collection_ended
            + self.dimension_gone
    }

    fn count(&mut self, reason: Reason, samples: u64) {
        let count = match reason {
            Reason::InvalidTime => &mut self.invalid_time,
            Reason::ClockBack => &mut self.clock_back,
            Reason::ChartRemoved => &mut self.chart_removed,
            Reason::CollectionEnded => &mut self.collection_ended,
            Reason::DimensionGone => &mut self.dimension_gone,
        };
        *count += samples;
    }

    fn since(&self, before: &Self) -> Self {
        Self {
            invalid_time: self.invalid_time - before.invalid_time,
            clock_back: self.clock_back - before.clock_back,
            chart_removed: self.chart_removed - before.chart_removed,
            collection_ended: self.collection_ended - before.collection_ended,
            dimension_gone: self.dimension_gone - before.dimension_gone,
        }
    }
}

impl std::ops::AddAssign for Refused {
    fn add_assign(&mut self, more: Self) {
        self.invalid_time += more.invalid_time;
        self.clock_back += more.clock_back;
        self.chart_removed += more.chart_removed;
        self.collection_ended += more.collection_ended;
        self.dimension_gone += more.dimension_gone;
    }
}

#[derive(Default)]
pub(crate) struct Refusals {
    all: Refused,
    /// What the log knows of.
    told: Refused,
    /// Seconds since boot.
    said_at: Option<Seconds>,
}

impl<O: Outward> Session<O> {
    /// Samples refused since the connection began.
    pub fn refused(&self) -> Refused {
        self.refusals.all
    }

    /// Call it with no chart locked: it logs.
    #[inline]
    pub(crate) fn refuse(&mut self, reason: Reason, samples: u64) {
        // asked at the end of every group, and nearly all have nothing
        if samples != 0 {
            self.count_refused(reason, samples);
        }
    }

    #[cold]
    fn count_refused(&mut self, reason: Reason, samples: u64) {
        self.refusals.all.count(reason, samples);
        if self.refusals.said_at.is_some() {
            self.report_refused(false);
            return;
        }
        // not `chart_state`: that defines a removed chart again
        let selected = self.selected.get_mut(self.current);
        let chart = self
            .scope
            .zip(selected)
            .and_then(|(at, s)| s.cache.get_mut(at))
            .map(|state| state.chart.id.clone())
            .unwrap_or_default();
        self.refusals.told = self.refusals.all;
        self.refusals.said_at = Some(self.now().0.since_boot);
        let (host, plugin) = self.peer_names(self.current);
        tracing::warn!(
            %host, plugin, chart = %&*chart, %reason, samples,
            "samples are refused; what follows is summed up once a minute at most"
        );
    }

    /// The sum of what was refused since the last line, when a minute passed since, or when this is the `last` chance.
    pub(crate) fn report_refused(&mut self, last: bool) {
        let Some(said_at) = self.refusals.said_at else {
            return;
        };
        if self.refusals.all == self.refusals.told {
            return;
        }
        let now = self.now().0.since_boot;
        if !last && now - said_at < SAY_EVERY {
            return;
        }
        let new = self.refusals.all.since(&self.refusals.told);
        self.refusals.told = self.refusals.all;
        self.refusals.said_at = Some(now);
        let (host, plugin) = self.peer_names(0);
        tracing::warn!(
            %host,
            plugin,
            samples = new.total(),
            invalid_time = new.invalid_time,
            clock_back = new.clock_back,
            chart_removed = new.chart_removed,
            collection_ended = new.collection_ended,
            dimension_gone = new.dimension_gone,
            "samples were refused since the last report"
        );
    }

    /// The name of the selected host `at` (0: that of the connection), and the file of the plugin, empty for a child.
    fn peer_names(&self, at: usize) -> (String, &str) {
        let host = self.selected.get(at);
        let host = host.map_or_else(String::new, |s| s.host.info().hostname.to_string());
        let plugin = match &self.peer {
            Peer::Plugin { filename, .. } => filename.as_str(),
            Peer::Child(_) => "",
        };
        (host, plugin)
    }
}
