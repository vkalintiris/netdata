// SPDX-License-Identifier: GPL-3.0-or-later
//! What collection needs of the daemon, for many threads that store at once.

use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
};

use nd_base::STORAGE_TIERS;

use crate::{Backfill, Hooks};

/// Every chart has it, so that an update does not count references to its host: all threads would wait for that counter.
pub(crate) struct Shared {
    pub hooks: Arc<dyn Hooks>,
    pub gap_when_lost: u32,
    pub backfill: Backfill,
    pub stored: StoredPoints,
    /// When it was last told that the clock was set back, in seconds since boot; zero before the first time.
    pub clock_told: AtomicI64,
}

/// Points for each tier.
pub(crate) type Points = [u64; STORAGE_TIERS];

const SHARDS: usize = 16;

/// Alone in its cache lines; processors load them in pairs.
#[derive(Default)]
#[repr(align(128))]
struct Shard([AtomicU64; STORAGE_TIERS]);

/// Each thread adds to one shard, so that they seldom wait for the same cache line.
#[derive(Default)]
pub(crate) struct StoredPoints([Shard; SHARDS]);

impl StoredPoints {
    pub fn add(&self, points: &Points) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        thread_local!(static MINE: Cell<Option<usize>> = const { Cell::new(None) });
        let mine = MINE.get().unwrap_or_else(|| {
            let mine = NEXT.fetch_add(1, Relaxed) % SHARDS;
            MINE.set(Some(mine));
            mine
        });
        let Some(shard) = self.0.get(mine) else {
            return;
        };
        for (sum, points) in shard
            .0
            .iter()
            .zip(points)
            .filter(|(_, points)| **points != 0)
        {
            sum.fetch_add(*points, Relaxed);
        }
    }
    pub fn total(&self) -> Points {
        let mut total = Points::default();
        for shard in &self.0 {
            for (sum, tier) in total.iter_mut().zip(&shard.0) {
                *sum = sum.wrapping_add(tier.load(Relaxed));
            }
        }
        total
    }
}
