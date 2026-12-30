// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens to the collection of a chart besides samples.

use std::sync::atomic::Ordering;

use nd_base::Seconds;

use super::store::Storing;
use crate::{Chart, ChartFlags, Host, Hosts};

impl Chart {
    /// The seconds between points from now on. Nothing changes when they are not between 1 and 2^31 - 1, or the chart was
    /// removed.
    #[cfg(test)]
    pub(crate) fn set_update_every(&self, update_every: u32) {
        let mut collection = self.lock_collection();
        if self.flags().contains(ChartFlags::REMOVED) {
            return;
        }
        if collection.follow_update_every(self, update_every) {
            self.show_interval();
        }
    }

    /// Gives the higher tiers what the lower ones have and they lack, before a child replicates. Otherwise the first point
    /// of a dimension does it, which delays its collector. Returns how many dimensions got points.
    pub fn backfill(&self, now: Seconds) -> usize {
        let mut storing = Storing::new(self);
        let mut filled = 0;
        for dimension in self.dimensions() {
            // one lock for each, so that a collector does not wait for all of them
            let mut collection = self.lock_collection();
            if self.check_collected().is_err() {
                break;
            }
            storing.update_every = self.update_every();
            if let Some(state) = collection.dimension_mut(&dimension) {
                filled += usize::from(state.backfill(&mut storing, now));
            }
        }
        self.shared.stored.add(&storing.stored);
        filled
    }

    /// Ends collection for good, because the daemon stops: what is in memory is stored, and the chart takes no samples any
    /// more. It stays in the index.
    pub fn end_collection(&self) {
        let mut collection = self.lock_collection();
        self.set_flags(ChartFlags::COLLECTION_FINISHED);
        for state in &mut collection.dimensions {
            state.finish_collectors(self.mode);
        }
        collection.groups.clear();
    }
}

impl Host {
    /// [`Chart::end_collection`] for all charts, and no chart can be added any more. It waits for those that are locked.
    /// Only a host that was archived since can be collected again.
    pub fn end_collection(&self) {
        let charts: Vec<_> = {
            let mut charts = self.charts.write();
            charts.closed = true;
            charts.by_id.values().cloned().collect()
        };
        for chart in charts {
            chart.end_collection();
        }
    }
}

impl Hosts {
    /// [`Host::end_collection`] for all hosts, and [`Self::define_host`] refuses from now on: the daemon stops.
    pub fn end_collection(&self) {
        // First, and hosts look at it under the locks that are taken next: none is added or opened unseen.
        self.has_ended.store(true, Ordering::Release);
        for host in self.all() {
            host.end_collection();
        }
    }
}
