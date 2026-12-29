// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens to the collection of a chart besides samples.

use nd_base::Seconds;

use super::store::Storing;
use crate::{Chart, ChartFlags};

impl Chart {
    /// The seconds between points from now on. Nothing changes when they are not between 1 and 2^31 - 1, or the chart was
    /// removed.
    pub fn set_update_every(&self, update_every: u32) {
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
