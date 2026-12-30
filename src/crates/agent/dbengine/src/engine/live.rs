// SPDX-License-Identifier: GPL-3.0-or-later
//! The metrics of a tier, and their pages that are not on disk yet.

use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use hashbrown::HashTable;
use hashbrown::hash_table::Entry as TableEntry;
use nd_base::Seconds;
use nd_storage::Retention;

use super::charge::Charge;
use super::sync::lock;
use super::tier::TierState;
use super::times::{Period, Times};
use crate::Uuid;
use crate::format::validate::ValidPage;
use crate::page::Page;

/// A page with its times. A clone shares the samples.
#[derive(Clone, Debug)]
pub struct PageData {
    pub(crate) start: Seconds,
    /// Of the last sample.
    pub end: Seconds,
    /// Zero only for a page with one sample whose frequency nobody knows.
    pub(crate) update_every: u32,
    /// The samples that the description of the page promises.
    pub(crate) entries: u32,
    pub(crate) page: Arc<Page>,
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
    pub(crate) page: Arc<Page>,
    pub(crate) start: Seconds,
    pub(crate) last: Seconds,
    pub(crate) update_every: u32,
    /// Its bytes among those of all pages being collected.
    pub(crate) charge: Charge,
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
    pub(crate) hot: Option<Hot>,
    /// Closed pages that wait for the writer, in the order in which they are written. After the clock was set back, a later
    /// one can have earlier samples.
    pub(crate) closed: Vec<PageData>,
}

/// The page that is being collected, and those that wait for the writer, are looked up: so one that is lost leaves no trace
/// in `times`, which is about the disk.
#[derive(Debug, Default)]
pub struct State {
    pub(crate) times: Times,
    pub(crate) update_every: u32,
    live: Option<Box<Live>>,
}

/// What a reader sees of a metric.
pub struct Seen {
    pub(crate) retention: Option<Retention>,
    /// The files have to be asked, see [`Times::unsure_from`]. Until then the retention can be too long.
    pub(crate) is_unsure: bool,
}

impl State {
    /// The samples up to the limit at this time of the clock. The rules are those of [`Times`].
    pub fn seen(&self, clock: Seconds) -> Seen {
        let limit = self.times.limit(clock);
        let (mut seen, mut ahead) = self.times.split(limit);
        if let Some(live) = self.live() {
            for page in &live.closed {
                let page = Period::new(page.start, page.end).split(page.update_every, limit);
                (seen, ahead) = (seen.and(page.0), ahead.and(page.1));
            }
            if let Some(hot) = &live.hot {
                let page = Period::new(hot.start, hot.last).split(hot.update_every, limit);
                // nothing begins with gaps
                if !hot.page.is_empty() || !seen.is_empty() {
                    (seen, ahead) = (seen.and(page.0), ahead.and(page.1));
                }
            }
        }
        let extent = if seen.is_empty() { ahead } else { seen };
        Seen {
            retention: (!extent.is_empty()).then_some(Retention {
                first: extent.first(),
                last: extent.last(),
            }),
            is_unsure: self.times.unsure_from(limit).is_some(),
        }
    }

    /// Begins the only collector of the metric, and returns the time after which it may store. `None` when there is one.
    pub fn begin(&mut self, update_every: u32, clock: Seconds) -> Option<Seconds> {
        if self.times.is_collected() {
            return None;
        }
        self.update_every = update_every;
        let limit = self.times.limit(clock);
        let seen = self.seen(clock).retention;
        let last = seen.map_or(0, |seen| seen.last);
        // of a metric that is ahead as a whole nothing counts
        let last = if last > limit { 0 } else { last };
        self.times.collected(last);
        Some(last)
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

    /// Takes out a closed page.
    pub fn remove_closed(&mut self, page: &Arc<Page>) -> Option<PageData> {
        let closed = &mut self.live.as_deref_mut()?.closed;
        let at = closed
            .iter()
            .position(|data| Arc::ptr_eq(&data.page, page))?;
        Some(closed.remove(at))
    }

    /// A closed page, unless it was deleted.
    pub fn closed(&self, page: &Arc<Page>) -> Option<&PageData> {
        let closed = &self.live.as_deref()?.closed;
        closed.iter().find(|data| Arc::ptr_eq(&data.page, page))
    }

    /// A closed page is on disk now.
    pub fn stored(&mut self, page: &Arc<Page>, clock: impl FnOnce() -> Seconds) {
        if let Some(data) = self.remove_closed(page) {
            self.times.add(Period::new(data.start, data.end), clock);
        }
        self.tidy();
    }

    /// Adds what a file has. The latest data that counts decides the frequency.
    pub fn expand(&mut self, pages: Period, update_every: u32, clock: Seconds) {
        let is_newer = self.times.are_latest(pages, clock);
        self.times.add(pages, || clock);
        if is_newer || self.update_every == 0 {
            self.propose_update_every(update_every);
        }
    }

    /// Zero is for unknown.
    fn propose_update_every(&mut self, update_every: u32) {
        if update_every != 0 {
            self.update_every = update_every;
        }
    }

    /// Forgets all samples, and returns the page being collected. The writer finds the closed pages gone.
    pub fn delete(&mut self) -> Option<Hot> {
        self.times.clear();
        self.live.take().and_then(|live| live.hot)
    }

    fn is_unused(&self) -> bool {
        self.live.is_none() && self.times.on_disk().is_empty()
    }

    /// Whether there can be older samples after `after` and before `before`, besides those of the page being collected.
    pub fn may_have_between(&self, after: Seconds, before: Seconds) -> bool {
        let is_between = |page: &PageData| page.end > after && page.start < before;
        self.times.may_have_between(after, before)
            || self
                .live()
                .is_some_and(|live| live.closed.iter().any(is_between))
    }

    /// Whether there are samples, at whatever time.
    pub fn has_samples(&self) -> bool {
        let in_memory = self.live().is_some_and(|live| {
            let hot = live.hot.as_ref();
            !live.closed.is_empty() || hot.is_some_and(|hot| !hot.page.is_empty())
        });
        in_memory || !self.times.on_disk().is_empty()
    }
}

/// A metric of one tier.
#[derive(Debug)]
pub struct Entry {
    pub(crate) uuid: Uuid,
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

    pub fn expand(&self, uuid: &Uuid, pages: Period, update_every: u32, clock: Seconds) {
        self.find_or_create(uuid, |entry| {
            entry.state().expand(pages, update_every, clock);
        });
    }

    pub fn update_every(&self, uuid: &Uuid) -> u32 {
        self.find(uuid, |entry| entry.state().update_every)
            .unwrap_or(0)
    }

    pub fn get(&self, uuid: &Uuid) -> Option<Arc<Entry>> {
        self.find(uuid, Arc::clone)
    }

    pub fn has_samples(&self, uuid: &Uuid) -> bool {
        self.find(uuid, |entry| entry.state().has_samples())
            .unwrap_or(false)
    }

    /// Calls `work` for every metric.
    pub fn for_each(&self, mut work: impl FnMut(&Arc<Entry>)) {
        for shard in &self.shards {
            // not under the lock of the shard: `work` may drop the last reference to a metric
            let entries: Vec<_> = lock(shard).iter().cloned().collect();
            entries.iter().for_each(&mut work);
        }
    }

    /// The metrics that may have samples on disk up to `time`, sorted.
    pub fn stored_until(&self, time: Seconds) -> Vec<Uuid> {
        let mut found = Vec::new();
        self.for_each(|entry| {
            if (1..=time).contains(&entry.state().times.on_disk().first()) {
                found.push(entry.uuid);
            }
        });
        found.sort_unstable();
        found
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
    pub(crate) tier: Arc<TierState>,
    pub(crate) entry: Arc<Entry>,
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

    pub fn retention(&self) -> Option<Retention> {
        self.tier.retention(&self.entry)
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
