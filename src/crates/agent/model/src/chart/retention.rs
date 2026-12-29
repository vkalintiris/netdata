// SPDX-License-Identifier: GPL-3.0-or-later
use nd_base::Seconds;
use nd_storage::Retention;

use crate::{Chart, Dimension};

impl Dimension {
    /// Over all tiers.
    pub fn retention(&self) -> Option<Retention> {
        self.metrics
            .iter()
            .filter_map(|metric| metric.retention())
            .reduce(cover)
    }
}

impl Chart {
    /// What can be queried: over all dimensions, of one tier or of all. For a chart that is collected it ends with the
    /// last update, which the engines may not show yet.
    pub fn retention(&self, tier: Option<usize>, now: Seconds) -> Option<Retention> {
        let stored = self
            .dimensions()
            .iter()
            .filter_map(|dimension| match tier {
                Some(tier) => dimension.metrics.get(tier)?.retention(),
                None => dimension.retention(),
            })
            .reduce(cover);
        let last = match self.last_updated() {
            0 => stored?.last,
            updated => updated,
        }
        .min(now);
        let first = stored
            .map(|stored| stored.first)
            .filter(|first| *first < last)
            .unwrap_or_else(|| last.saturating_sub(self.update_every().into()));
        Some(Retention { first, last })
    }
}

fn cover(a: Retention, b: Retention) -> Retention {
    Retention {
        first: a.first.min(b.first),
        last: a.last.max(b.last),
    }
}
