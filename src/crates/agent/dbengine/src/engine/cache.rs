// SPDX-License-Identifier: GPL-3.0-or-later
//! The cache of what can be read again: decoded pages, uncompressed extents and blocks of journals v2.
//!
//! Each shard is an S3-FIFO: a value enters a small queue, moves to the main queue if it was used again when it reaches
//! the front, and else leaves. So reading a year of one chart does not push out what dashboards read all the time.
//!
//! A query over all metrics of a time needs each extent again for each of its up to 109 metrics. When the extents do not
//! fit, every page costs the reading of a whole extent. So the cache remembers which extents have left, and one that comes
//! back shows that it was too small: it then grows by that extent, up to a limit that depends on the free memory of the
//! system. It shrinks again when no extent has come back for a while.

use std::collections::VecDeque;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use hashbrown::{DefaultHashBuilder, HashMap};
use nd_base::Seconds;

use super::error::ReadError;
use super::live::PageData;
use super::sync::lock;
use crate::Uuid;
use crate::format::extent::DecodedExtent;

/// The first number is that of the datafile in this process; it is never used again for another file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Page {
        file: u64,
        uuid: Uuid,
        start: Seconds,
    },
    Extent {
        file: u64,
        offset: u64,
    },
    /// A block of the journal v2.
    Index {
        file: u64,
        block: u32,
    },
}

pub type SharedExtent = Arc<DecodedExtent<'static>>;

#[derive(Clone, Debug)]
pub enum Value {
    Page(PageData),
    Extent(SharedExtent),
    Index(Arc<[u8]>),
}

impl Value {
    /// The memory it takes, with what the cache itself needs for it.
    fn weight(&self) -> u64 {
        const OVERHEAD: usize = 160;
        let bytes = match self {
            Self::Page(data) => data.page.memory_len(),
            Self::Extent(extent) => extent.memory_len(),
            Self::Index(block) => block.len(),
        };
        (bytes + OVERHEAD) as u64
    }
}

/// Uses that count. More of them do not keep a value longer.
const MAX_USES: u8 = 3;
const MAX_SHARDS: usize = 16;
/// A shard must hold several extents.
const MIN_SHARD_BYTES: u64 = 4 << 20;

struct Slot {
    value: Value,
    weight: u64,
    uses: u8,
    main: bool,
}

#[derive(Default)]
struct Shard {
    slots: HashMap<Key, Slot>,
    /// Every key is in exactly one of the queues.
    small: VecDeque<Key>,
    main: VecDeque<Key>,
    small_bytes: u64,
    bytes: u64,
    /// Extents that have left, oldest first, and their weights.
    left: VecDeque<Key>,
    left_weights: HashMap<Key, u64>,
    left_bytes: u64,
    /// Counted here, under the lock that every look takes anyway: one counter for all would pass between the processors.
    hits: u64,
    misses: u64,
}

impl Shard {
    /// Returns the weight of an extent that came back.
    fn insert(&mut self, key: Key, value: Value) -> u64 {
        let weight = value.weight();
        if let Some(slot) = self.slots.get_mut(&key) {
            self.bytes = self.bytes - slot.weight + weight;
            if !slot.main {
                self.small_bytes = self.small_bytes - slot.weight + weight;
            }
            slot.value = value;
            slot.weight = weight;
            return 0;
        }
        let came_back = self.left_weights.remove(&key).unwrap_or(0);
        self.left_bytes -= came_back;
        let main = came_back > 0;
        self.slots.insert(
            key,
            Slot {
                value,
                weight,
                uses: 0,
                main,
            },
        );
        if main {
            self.main.push_back(key);
        } else {
            self.small.push_back(key);
            self.small_bytes += weight;
        }
        self.bytes += weight;
        came_back
    }

    /// Remembers an extent that leaves, among the last `limit` bytes of them.
    fn remember(&mut self, key: Key, weight: u64, limit: u64) {
        self.left.push_back(key);
        self.left_bytes += weight;
        self.left_bytes -= self.left_weights.insert(key, weight).unwrap_or(0);
        while self.left_bytes > limit
            && let Some(oldest) = self.left.pop_front()
        {
            self.left_bytes -= self.left_weights.remove(&oldest).unwrap_or(0);
        }
        // those that came back are still in the queue
        if self.left.len() > 2 * self.left_weights.len() + 16 {
            let known = &self.left_weights;
            self.left.retain(|key| known.contains_key(key));
        }
    }

    /// Returns how many values left. The extents among them are remembered up to `remembered` bytes.
    fn shrink(&mut self, capacity: u64, remembered: u64) -> u64 {
        let mut evicted = 0;
        while self.bytes > capacity {
            let from_small = self.small_bytes > capacity / 10 || self.main.is_empty();
            let queue = if from_small {
                &mut self.small
            } else {
                &mut self.main
            };
            let Some(key) = queue.pop_front() else {
                break;
            };
            let Some(slot) = self.slots.get_mut(&key) else {
                continue;
            };
            if from_small {
                self.small_bytes -= slot.weight;
            }
            if slot.uses > 0 {
                slot.uses -= 1;
                slot.main = true;
                self.main.push_back(key);
                continue;
            }
            let weight = slot.weight;
            self.bytes -= weight;
            self.slots.remove(&key);
            if matches!(key, Key::Extent { .. }) {
                self.remember(key, weight, remembered);
            }
            evicted += 1;
        }
        evicted
    }
}

/// Counters since the start, and sizes now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStatistics {
    pub bytes: u64,
    pub(crate) capacity: u64,
    pub(crate) entries: u64,
    pub hits: u64,
    pub misses: u64,
    pub evicted: u64,
}

type Loading = Arc<OnceLock<Result<SharedExtent, ReadError>>>;

pub struct Cache {
    shards: Box<[Mutex<Shard>]>,
    hasher: DefaultHashBuilder,
    /// The wanted size, what the cache has grown beyond it, and the most that it may.
    capacity: AtomicU64,
    growth: AtomicU64,
    max_growth: AtomicU64,
    /// Extents have come back since the last look.
    came_back: AtomicBool,
    bytes: AtomicU64,
    evicted: AtomicU64,
    /// Extents that some thread is loading. The others that need one wait for it.
    loading: Mutex<HashMap<Key, Loading>>,
}

impl Cache {
    pub fn new(capacity: u64) -> Self {
        let shards = (capacity / MIN_SHARD_BYTES).clamp(1, MAX_SHARDS as u64) as usize;
        Self {
            shards: (0..shards).map(|_| Mutex::default()).collect(),
            hasher: DefaultHashBuilder::default(),
            capacity: AtomicU64::new(capacity),
            growth: AtomicU64::new(0),
            max_growth: AtomicU64::new(0),
            came_back: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
            loading: Mutex::default(),
        }
    }

    fn shard(&self, key: &Key) -> &Mutex<Shard> {
        let hash = self.hasher.hash_one(key) as usize;
        &self.shards[hash % self.shards.len()]
    }

    fn change(&self, shard: &mut Shard, change: impl FnOnce(&mut Shard)) {
        let before = shard.bytes;
        change(shard);
        let shards = self.shards.len() as u64;
        let capacity = self.capacity() / shards;
        // one that would have left a cache of the largest size too says nothing
        let evicted = shard.shrink(capacity, self.max_growth.load(Relaxed) / shards);
        self.evicted.fetch_add(evicted, Relaxed);
        // wraps for a shrinking shard, and so does the sum
        self.bytes
            .fetch_add(shard.bytes.wrapping_sub(before), Relaxed);
    }

    pub fn insert(&self, key: Key, value: Value) {
        self.change(&mut lock(self.shard(&key)), |shard| {
            let came_back = shard.insert(key, value);
            if came_back > 0 {
                self.grow(came_back);
            }
        });
    }

    /// The size that it may have now.
    pub fn capacity(&self) -> u64 {
        self.capacity.load(Relaxed) + self.growth.load(Relaxed)
    }

    fn grow(&self, bytes: u64) {
        let max = self.max_growth.load(Relaxed);
        // two threads at once may add only one of the extents: the next one adds more
        let growth = self.growth.load(Relaxed).saturating_add(bytes).min(max);
        self.growth.store(growth, Relaxed);
        self.came_back.store(true, Relaxed);
    }

    pub fn get(&self, key: &Key) -> Option<Value> {
        self.look(key, true)
    }

    /// As [`get`](Self::get), for a caller that may leave what is missing to a later `get`: that one counts the miss. If the
    /// caller makes it instead, it calls [`count_miss`](Self::count_miss).
    pub fn find(&self, key: &Key) -> Option<Value> {
        self.look(key, false)
    }

    pub fn count_miss(&self, key: &Key) {
        lock(self.shard(key)).misses += 1;
    }

    fn look(&self, key: &Key, count_miss: bool) -> Option<Value> {
        let mut shard = lock(self.shard(key));
        let found = shard.slots.get_mut(key).map(|slot| {
            slot.uses = (slot.uses + 1).min(MAX_USES);
            slot.value.clone()
        });
        if found.is_some() {
            shard.hits += 1;
        } else if count_miss {
            shard.misses += 1;
        }
        found
    }

    pub fn page(&self, key: &Key) -> Option<PageData> {
        match self.get(key)? {
            Value::Page(page) => Some(page),
            _ => None,
        }
    }

    /// The extent of `key`, which `load` reads if it is not here. Threads that need the same one read it once.
    pub fn extent(
        &self,
        key: Key,
        load: impl FnOnce() -> Result<DecodedExtent<'static>, ReadError>,
    ) -> Result<SharedExtent, ReadError> {
        if let Some(Value::Extent(extent)) = self.get(&key) {
            return Ok(extent);
        }
        let loading = Arc::clone(lock(&self.loading).entry(key).or_default());
        let mut loaded_here = false;
        let result = loading
            .get_or_init(|| {
                loaded_here = true;
                let extent = Arc::new(load()?);
                self.insert(key, Value::Extent(Arc::clone(&extent)));
                Ok(extent)
            })
            .clone();
        if loaded_here {
            lock(&self.loading).remove(&key);
        }
        result
    }

    /// Sets the wanted size, and how far the cache may grow beyond it.
    pub fn set_capacity(&self, capacity: u64, max_growth: u64) {
        let before = self.capacity();
        self.capacity.store(capacity, Relaxed);
        self.max_growth.store(max_growth, Relaxed);
        self.growth.fetch_min(max_growth, Relaxed);
        self.shrink_from(before);
    }

    /// Whether an extent has come back since the last call.
    pub fn was_too_small(&self) -> bool {
        self.came_back.swap(false, Relaxed)
    }

    /// Gives back a part of the growth.
    pub fn give_back(&self) {
        const LEAST: u64 = 1 << 20;
        let before = self.capacity();
        let growth = self.growth.load(Relaxed);
        self.growth
            .store(growth.saturating_sub((growth / 16).max(LEAST)), Relaxed);
        self.shrink_from(before);
    }

    fn shrink_from(&self, before: u64) {
        if self.capacity() < before {
            for shard in &self.shards {
                self.change(&mut lock(shard), |_| {});
            }
        }
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Relaxed)
    }

    pub fn statistics(&self) -> CacheStatistics {
        let (mut entries, mut hits, mut misses) = (0, 0, 0);
        for shard in &self.shards {
            let shard = lock(shard);
            entries += shard.slots.len() as u64;
            hits += shard.hits;
            misses += shard.misses;
        }
        CacheStatistics {
            bytes: self.bytes(),
            capacity: self.capacity(),
            entries,
            hits,
            misses,
            evicted: self.evicted.load(Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(n: u32) -> (Key, Value) {
        let key = Key::Index { file: 1, block: n };
        (key, Value::Index(vec![0; 4096].into()))
    }

    #[test]
    fn a_scan_does_not_push_out_what_is_used() {
        let cache = Cache::new(1 << 20);
        for n in 0..50 {
            let (key, value) = block(n);
            cache.insert(key, value);
        }
        for n in 0..50 {
            assert!(cache.get(&block(n).0).is_some());
        }
        for n in 1000..100_000 {
            let (key, value) = block(n);
            cache.insert(key, value);
            assert!(cache.bytes() <= 1 << 20);
        }
        let kept = (0..50).filter(|&n| cache.get(&block(n).0).is_some());
        assert_eq!(kept.count(), 50);
    }

    #[test]
    fn a_smaller_capacity_holds_at_once() {
        let cache = Cache::new(64 << 20);
        for n in 0..10_000 {
            let (key, value) = block(n);
            cache.insert(key, value);
        }
        assert!(cache.bytes() > 40_000_000);
        cache.set_capacity(1 << 20, 0);
        assert!(cache.bytes() <= 1 << 20);
        cache.set_capacity(0, 0);
        let statistics = cache.statistics();
        assert_eq!((statistics.bytes, statistics.entries), (0, 0));
        // values pass through an empty cache
        cache.insert(block(1).0, block(1).1);
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn an_extent_is_loaded_once_and_a_failure_is_not_kept() {
        let cache = Cache::new(0);
        let key = Key::Extent { file: 1, offset: 0 };
        let error = ReadError::new(super::super::error::ReadCause::Checksum, 0);
        for _ in 0..2 {
            let mut loads = 0;
            let result = cache.extent(key, || {
                loads += 1;
                Err(error)
            });
            assert_eq!((result.err(), loads), (Some(error), 1));
        }
        assert!(lock(&cache.loading).is_empty());
    }

    #[test]
    fn values_that_come_back_make_the_cache_grow_and_time_makes_it_shrink() {
        // blocks take the part of extents
        let key = |n: u64| Key::Extent { file: 1, offset: n };
        let read_all = |cache: &Cache| {
            let mut missing = 0;
            for n in 0..1000 {
                if cache.get(&key(n)).is_none() {
                    missing += 1;
                    cache.insert(key(n), block(0).1);
                }
            }
            missing
        };
        let cache = Cache::new(1 << 20);
        cache.set_capacity(1 << 20, 0);
        assert_eq!((0..4).map(|_| read_all(&cache)).max(), Some(1000));
        assert!(!cache.was_too_small());

        // not enough for all of them: growing would not help
        cache.set_capacity(1 << 20, 1 << 20);
        read_all(&cache);
        read_all(&cache);
        assert!(!cache.was_too_small());
        assert_eq!(cache.statistics().capacity, 1 << 20);

        cache.set_capacity(1 << 20, 16 << 20);
        for _ in 0..3 {
            read_all(&cache);
        }
        assert!(cache.was_too_small());
        assert!(read_all(&cache) < 10);
        let statistics = cache.statistics();
        assert!(statistics.capacity <= 6 << 20, "{statistics:?}");
        for _ in 0..100 {
            cache.give_back();
        }
        let statistics = cache.statistics();
        assert_eq!(statistics.capacity, 1 << 20);
        assert!(statistics.bytes <= 1 << 20);
    }
}
