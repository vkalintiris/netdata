// SPDX-License-Identifier: GPL-3.0-or-later
//! The cache of what can be read again: decoded pages, uncompressed extents and blocks of journals v2.
//!
//! Each shard is an S3-FIFO: a value enters a small queue, moves to the main queue if it was used again when it reaches
//! the front, and else leaves. So reading a year of one chart does not push out what dashboards read all the time.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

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
}

impl Shard {
    fn insert(&mut self, key: Key, value: Value) {
        let weight = value.weight();
        if let Some(slot) = self.slots.get_mut(&key) {
            self.bytes = self.bytes - slot.weight + weight;
            if !slot.main {
                self.small_bytes = self.small_bytes - slot.weight + weight;
            }
            slot.value = value;
            slot.weight = weight;
            return;
        }
        self.slots.insert(
            key,
            Slot {
                value,
                weight,
                uses: 0,
                main: false,
            },
        );
        self.small.push_back(key);
        self.small_bytes += weight;
        self.bytes += weight;
    }

    /// Returns how many values left.
    fn shrink(&mut self, capacity: u64) -> u64 {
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
            self.bytes -= slot.weight;
            self.slots.remove(&key);
            evicted += 1;
        }
        evicted
    }
}

/// Counters since the start, and sizes now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStatistics {
    pub bytes: u64,
    pub capacity: u64,
    pub entries: u64,
    pub hits: u64,
    pub misses: u64,
    pub evicted: u64,
}

type Loading = Arc<OnceLock<Result<SharedExtent, ReadError>>>;

pub struct Cache {
    shards: Box<[Mutex<Shard>]>,
    hasher: RandomState,
    capacity: AtomicU64,
    bytes: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    evicted: AtomicU64,
    /// Extents that some thread is loading. The others that need one wait for it.
    loading: Mutex<HashMap<Key, Loading>>,
}

impl Cache {
    pub fn new(capacity: u64) -> Self {
        let shards = (capacity / MIN_SHARD_BYTES).clamp(1, MAX_SHARDS as u64) as usize;
        Self {
            shards: (0..shards).map(|_| Mutex::default()).collect(),
            hasher: RandomState::new(),
            capacity: AtomicU64::new(capacity),
            bytes: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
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
        let evicted = shard.shrink(self.capacity.load(Relaxed) / self.shards.len() as u64);
        self.evicted.fetch_add(evicted, Relaxed);
        // wraps for a shrinking shard, and so does the sum
        self.bytes
            .fetch_add(shard.bytes.wrapping_sub(before), Relaxed);
    }

    pub fn insert(&self, key: Key, value: Value) {
        self.change(&mut lock(self.shard(&key)), |shard| {
            shard.insert(key, value)
        });
    }

    pub fn get(&self, key: &Key) -> Option<Value> {
        let mut shard = lock(self.shard(key));
        let found = shard.slots.get_mut(key).map(|slot| {
            slot.uses = (slot.uses + 1).min(MAX_USES);
            slot.value.clone()
        });
        drop(shard);
        let counter = if found.is_some() {
            &self.hits
        } else {
            &self.misses
        };
        counter.fetch_add(1, Relaxed);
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

    pub fn set_capacity(&self, capacity: u64) {
        let before = self.capacity.swap(capacity, Relaxed);
        if capacity < before {
            for shard in &self.shards {
                self.change(&mut lock(shard), |_| {});
            }
        }
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Relaxed)
    }

    pub fn statistics(&self) -> CacheStatistics {
        CacheStatistics {
            bytes: self.bytes(),
            capacity: self.capacity.load(Relaxed),
            entries: self.shards.iter().map(|s| lock(s).slots.len() as u64).sum(),
            hits: self.hits.load(Relaxed),
            misses: self.misses.load(Relaxed),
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
        cache.set_capacity(1 << 20);
        assert!(cache.bytes() <= 1 << 20);
        cache.set_capacity(0);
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
}
