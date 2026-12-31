// SPDX-License-Identifier: GPL-3.0-or-later
//! The identities of stored charts and dimensions that have no samples, and so are not in the catalogue.
//!
//! What has none now can have them again: when the clock is right, a file is readable or dbengine runs again. So no
//! identity is made anew while a row has one. Ids are kept as hashes: rows without samples can be many.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    sync::atomic::{AtomicI64, Ordering::Relaxed},
    time::{Duration, Instant},
};

use nd_base::Seconds;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::{Host, LiveChart, Unreadable, load::remember};

/// Identities are kept so long. The clean-up of the database, which removes the rows of metrics without samples, looks
/// at the dimensions for the first time half an hour after the start.
const KEEP_IDENTITIES: Seconds = 3600;
/// How often a database that cannot be read is tried again for an identity.
const RETRY: Duration = Duration::from_secs(60);

/// Those of one host. Each has a lock of its own: a look does not wait while the database is read again.
#[derive(Default)]
pub(crate) struct StoredIdentities {
    /// Of what is stored and not listed. Dropped with the instances, and read again with them.
    pub known: Mutex<Identities>,
    pub read_at: AtomicI64,
    /// Set while not all could be read: when to try again.
    pub retry: Mutex<Option<Instant>>,
}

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

impl<L: LiveChart> Host<L> {
    /// Reads only the identities of what is stored.
    pub(crate) fn remember_identities(&self) -> Result<(), Unreadable> {
        let backend = self.backend();
        let charts = backend.read_charts(&self.guid, &mut |row| {
            self.stored.known.lock().add_chart(row.id, row.uuid);
        });
        let dimensions = backend.read_dimensions(&self.guid, &mut |row| remember(self, &row));
        self.stored.read_at.store(self.now(), Relaxed);
        charts.and(dimensions)
    }

    /// Reads again first when something could not be read, but not for each chart while the database stays broken.
    pub(crate) fn stored_identity(
        &self,
        look: impl Fn(&Identities) -> Option<Uuid>,
    ) -> Option<Uuid> {
        if let Some(found) = look(&self.stored.known.lock()) {
            return Some(found);
        }
        let mut retry = self.stored.retry.lock();
        let now = Instant::now();
        if retry.is_some_and(|at| now >= at) {
            *retry = self.remember_identities().err().map(|_| now + RETRY);
        }
        drop(retry);
        look(&self.stored.known.lock())
    }

    /// Frees the identities once the clean-up of the database has had its time: what has no samples has no row then,
    /// unless rows are kept.
    pub(crate) fn forget_identities(&self, now: Seconds) {
        if now.saturating_sub(self.stored.read_at.load(Relaxed)) >= KEEP_IDENTITIES
            && !self.backend().keeps_identities()
            && self.stored.retry.lock().is_none()
            && !self.partly_loaded.load(Relaxed)
        {
            *self.stored.known.lock() = Identities::default();
        }
    }
}
