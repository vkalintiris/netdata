// SPDX-License-Identifier: GPL-3.0-or-later
//! The metrics of a tier, and their pages that are not on disk yet.

use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use hashbrown::HashTable;
use hashbrown::hash_table::Entry as TableEntry;
use nd_base::Seconds;
use nd_storage::Retention;

use super::sync::lock;
use super::tier::TierState;
use crate::Uuid;
use crate::format::validate::ValidPage;
use crate::page::Page;

/// A page with its times. A clone shares the samples.
#[derive(Clone, Debug)]
pub struct PageData {
    pub start: Seconds,
    /// Of the last sample.
    pub end: Seconds,
    /// Zero only for a page with one sample whose frequency nobody knows.
    pub update_every: u32,
    /// The samples that the description of the page promises.
    pub entries: u32,
    pub page: Arc<Page>,
}

impl PageData {
    pub fn from_disk(valid: &ValidPage, page: Page) -> Self {
        let entries = u32::try_from(valid.entries).unwrap_or(u32::MAX);
        let used = u32::from(page.used());
        let end = if used < entries {
            valid.start_time_s
                + Seconds::from(used.saturating_sub(1)) * Seconds::from(valid.update_every_s)
        } else {
            valid.end_time_s
        };
        Self {
            start: valid.start_time_s,
            end,
            update_every: valid.update_every_s,
            entries,
            page: Arc::new(page),
        }
    }

    /// The samples that can be read.
    pub fn slots(&self) -> u32 {
        self.entries.min(u32::from(self.page.used()))
    }
}

/// The page that is being collected. Readers that share it make the next append copy it.
#[derive(Debug)]
pub struct Hot {
    pub page: Arc<Page>,
    pub start: Seconds,
    pub last: Seconds,
    pub update_every: u32,
}

impl Hot {
    pub fn data(&self) -> PageData {
        PageData {
            start: self.start,
            end: self.last,
            update_every: self.update_every,
            entries: u32::from(self.page.used()),
            page: Arc::clone(&self.page),
        }
    }
}

#[derive(Debug, Default)]
pub struct Live {
    pub hot: Option<Hot>,
    /// Closed pages that wait for the writer, oldest first.
    pub closed: Vec<PageData>,
}

/// Times are kept in 32 bits, because there can be millions of metrics.
#[derive(Debug, Default)]
pub struct State {
    first: u32,
    /// The last sample of the closed pages.
    last: u32,
    pub update_every: u32,
    live: Option<Box<Live>>,
}

fn second(time: Seconds) -> u32 {
    u32::try_from(time.max(0)).unwrap_or(u32::MAX)
}

impl State {
    pub fn first(&self) -> Seconds {
        self.first.into()
    }

    /// The last sample, also when it is only in the page being collected.
    pub fn latest(&self) -> Seconds {
        let hot = self.live.as_ref().and_then(|live| live.hot.as_ref());
        hot.map_or(0, |hot| hot.last).max(self.last.into())
    }

    pub fn retention(&self) -> Option<Retention> {
        let (first, last) = (self.first(), self.latest());
        (first != 0 && first <= last).then_some(Retention { first, last })
    }

    pub fn live(&self) -> Option<&Live> {
        self.live.as_deref()
    }

    pub fn live_mut(&mut self) -> &mut Live {
        self.live.get_or_insert_default()
    }

    /// Gives back the memory of a metric that is not collected.
    pub fn tidy(&mut self) {
        if let Some(live) = &self.live
            && live.hot.is_none()
            && live.closed.is_empty()
        {
            self.live = None;
        }
    }

    pub fn lower_first(&mut self, time: Seconds) {
        let time = second(time);
        if time != 0 && (self.first == 0 || time < self.first) {
            self.first = time;
        }
    }

    pub fn raise_last(&mut self, time: Seconds) {
        self.last = self.last.max(second(time));
    }

    /// Adds what a file has. Zero times mean unknown. The latest data decides the frequency.
    pub fn expand(&mut self, first: Seconds, last: Seconds, update_every: u32) {
        self.lower_first(first);
        let newer = last > Seconds::from(self.last);
        self.raise_last(last);
        if update_every != 0 && (newer || self.update_every == 0) {
            self.update_every = update_every;
        }
    }

    /// Nothing is on disk any more before `first`, or at all. What is in memory stays.
    pub fn set_oldest_on_disk(&mut self, first: Option<Seconds>) {
        if let Some(first) = first {
            self.first = self.first.max(second(first));
            return;
        }
        let live = self.live.as_deref();
        let closed = live.and_then(|live| live.closed.first());
        let hot = live
            .and_then(|live| live.hot.as_ref())
            .filter(|hot| !hot.page.is_empty());
        self.first = closed
            .map(|page| page.start)
            .or(hot.map(|hot| hot.start))
            .map_or(0, second);
        if closed.is_none() {
            self.last = 0;
        }
    }

    /// Forgets all samples. The page being collected starts again by itself.
    pub fn delete(&mut self) -> (Option<Hot>, Vec<PageData>) {
        (self.first, self.last) = (0, 0);
        self.live
            .take()
            .map_or_else(Default::default, |live| (live.hot, live.closed))
    }

    fn is_unused(&self) -> bool {
        self.live.is_none() && self.retention().is_none()
    }
}

/// A metric of one tier.
#[derive(Debug)]
pub struct Entry {
    pub uuid: Uuid,
    refs: AtomicU32,
    state: Mutex<State>,
}

impl Entry {
    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

const SHARDS: usize = 64;

/// The metrics by UUID.
pub struct Registry {
    shards: [Mutex<HashTable<Arc<Entry>>>; SHARDS],
    hasher: RandomState,
    count: AtomicU64,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::default()),
            hasher: RandomState::new(),
            count: AtomicU64::new(0),
        }
    }
}

impl Registry {
    fn shard(&self, uuid: &Uuid) -> (u64, &Mutex<HashTable<Arc<Entry>>>) {
        let hash = self.hasher.hash_one(uuid);
        // the table uses the highest bits
        (hash, &self.shards[(hash >> 32) as usize % SHARDS])
    }

    pub fn len(&self) -> u64 {
        self.count.load(Relaxed)
    }

    /// Works on a metric while the registry keeps it.
    fn find<T>(&self, uuid: &Uuid, work: impl FnOnce(&Arc<Entry>) -> T) -> Option<T> {
        let (hash, shard) = self.shard(uuid);
        lock(shard)
            .find(hash, |entry| entry.uuid == *uuid)
            .map(work)
    }

    /// The same for a metric that may be new.
    fn find_or_create<T>(&self, uuid: &Uuid, work: impl FnOnce(&Arc<Entry>) -> T) -> T {
        let (hash, shard) = self.shard(uuid);
        let mut table = lock(shard);
        let place = table.entry(
            hash,
            |entry| entry.uuid == *uuid,
            |entry| self.hasher.hash_one(entry.uuid),
        );
        match place {
            TableEntry::Occupied(place) => work(place.get()),
            TableEntry::Vacant(place) => {
                self.count.fetch_add(1, Relaxed);
                let entry = Arc::new(Entry {
                    uuid: *uuid,
                    refs: AtomicU32::new(0),
                    state: Mutex::default(),
                });
                work(place.insert(entry).get())
            }
        }
    }

    pub fn expand(&self, uuid: &Uuid, first: Seconds, last: Seconds, update_every: u32) {
        self.find_or_create(uuid, |entry| {
            entry.state().expand(first, last, update_every);
        });
    }

    pub fn update_every(&self, uuid: &Uuid) -> u32 {
        self.find(uuid, |entry| entry.state().update_every)
            .unwrap_or(0)
    }

    pub fn retention(&self, uuid: &Uuid) -> Option<Retention> {
        self.find(uuid, |entry| entry.state().retention())?
    }

    /// Calls `work` for every metric.
    pub fn for_each(&self, mut work: impl FnMut(&Arc<Entry>)) {
        for shard in &self.shards {
            // not under the lock of the shard: `work` may drop the last reference to a metric
            let entries: Vec<_> = lock(shard).iter().cloned().collect();
            entries.iter().for_each(&mut work);
        }
    }

    fn remove_unused(&self, uuid: &Uuid) {
        let (hash, shard) = self.shard(uuid);
        if let Ok(entry) = lock(shard).find_entry(hash, |entry| entry.uuid == *uuid)
            && entry.get().refs.load(Relaxed) == 0
            && entry.get().state().is_unused()
        {
            entry.remove();
            self.count.fetch_sub(1, Relaxed);
        }
    }
}

/// Keeps a metric registered. When the last one goes and the metric has no samples, it is forgotten.
pub struct MetricRef {
    pub tier: Arc<TierState>,
    pub entry: Arc<Entry>,
}

impl MetricRef {
    pub fn new(tier: &Arc<TierState>, entry: &Arc<Entry>) -> Self {
        entry.refs.fetch_add(1, Relaxed);
        Self {
            tier: Arc::clone(tier),
            entry: Arc::clone(entry),
        }
    }

    pub fn find(tier: &Arc<TierState>, uuid: &Uuid) -> Option<Self> {
        tier.registry.find(uuid, |entry| Self::new(tier, entry))
    }

    pub fn find_or_create(tier: &Arc<TierState>, uuid: &Uuid) -> Self {
        tier.registry
            .find_or_create(uuid, |entry| Self::new(tier, entry))
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.entry.state()
    }
}

impl Clone for MetricRef {
    fn clone(&self) -> Self {
        Self::new(&self.tier, &self.entry)
    }
}

impl Drop for MetricRef {
    fn drop(&mut self) {
        if self.entry.refs.fetch_sub(1, Relaxed) == 1 && self.state().is_unused() {
            self.tier.registry.remove_unused(&self.entry.uuid);
        }
    }
}
