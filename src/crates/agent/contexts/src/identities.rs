// SPDX-License-Identifier: GPL-3.0-or-later
//! The identities of stored charts and dimensions that have no samples, and so are not in the catalogue.
//!
//! What has none now can have them again: when the clock is right, a file is readable or dbengine runs again. So no
//! identity is made anew while a row has one. Ids are kept as hashes: rows without samples can be many.

use std::hash::{DefaultHasher, Hash, Hasher};

use rustc_hash::FxHashMap;
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct Identities {
    charts: FxHashMap<u64, Uuid>,
    /// Under the identity of their chart, as another chart row of the same id has its own. With the order of creation:
    /// of two rows with the same ids, the newer one has the current samples.
    dimensions: FxHashMap<u64, (i64, Uuid)>,
}

fn key(id: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

impl Identities {
    /// `id` is `type.id`, here and below.
    pub(crate) fn add_chart(&mut self, id: &str, uuid: Uuid) {
        self.charts.insert(key(id), uuid);
    }

    pub(crate) fn add_dimension(&mut self, chart: Uuid, id: &str, rowid: i64, uuid: Uuid) {
        let row = self
            .dimensions
            .entry(key((chart, id)))
            .or_insert((rowid, uuid));
        if rowid > row.0 {
            *row = (rowid, uuid);
        }
    }

    /// Of a metric that was freed and whose row stays: it was the current one.
    pub(crate) fn keep_dimension(&mut self, chart: Uuid, id: &str, uuid: Uuid) {
        self.dimensions.insert(key((chart, id)), (i64::MAX, uuid));
    }

    pub(crate) fn chart(&self, id: &str) -> Option<Uuid> {
        self.charts.get(&key(id)).copied()
    }

    /// Only that of this chart: under another one it would show the samples of that.
    pub(crate) fn dimension(&self, chart: Uuid, id: &str) -> Option<Uuid> {
        self.dimensions.get(&key((chart, id))).map(|row| row.1)
    }
}
