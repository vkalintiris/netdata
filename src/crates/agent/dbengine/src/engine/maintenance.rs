// SPDX-License-Identifier: GPL-3.0-or-later
//! What is done by the clock: the size of the cache, and the checks of the files.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tracing::error;

use super::guard::contain;
use super::sync::{lock, wait_for};
use super::tier::TierState;
use super::{EngineConfig, Shared};

/// The cache keeps its growth for this long after an extent has come back.
const KEEP_GROWTH: Duration = Duration::from_secs(60);
/// After it panicked, the memory of the system is not asked for.
const PAUSE: Duration = Duration::from_secs(60);

pub struct Maintenance {
    pub(crate) shared: Arc<Shared>,
    pub(crate) tiers: Vec<Arc<TierState>>,
    pub(crate) stop: Arc<(Mutex<bool>, Condvar)>,
}

impl Maintenance {
    pub fn run(self) {
        let (stop, condition) = &*self.stop;
        let mut last_check = Instant::now();
        let mut panicked: Option<Instant> = None;
        let mut last_growth = Instant::now();
        let mut stopped = lock(stop);
        while !*stopped {
            drop(stopped);
            let shared = &self.shared;
            let mut available = None;
            if panicked.is_none_or(|at| at.elapsed() >= PAUSE) {
                match contain(shared.config.available_memory) {
                    Ok(memory) => (available, panicked) = (memory, None),
                    Err(panic) => {
                        panicked = Some(Instant::now());
                        error!("DBENGINE: cannot ask for the memory of the system: {panic}");
                    }
                }
            }
            let capacity = cache_bytes(
                &shared.config,
                shared.hot_bytes.load(Relaxed),
                shared.dirty_total(),
                shared.cache.bytes(),
                available,
            );
            let max_growth = max_growth(&shared.config, available);
            shared.cache.set_capacity(capacity, max_growth);
            if shared.cache.was_too_small() {
                last_growth = Instant::now();
            } else if last_growth.elapsed() >= KEEP_GROWTH {
                shared.cache.give_back();
            }
            if last_check.elapsed() >= Duration::from_secs(60) {
                last_check = Instant::now();
                self.tiers.iter().for_each(|tier| tier.ask_for_check());
            }
            stopped = lock(stop);
            if !*stopped {
                stopped = wait_for(condition, stopped, Duration::from_secs(1));
            }
        }
    }
}

/// The size of the cache. As in C, 70% of the configured size is for pages and 30% for extents, and both grow with the pages
/// that are being collected, up to about as much again: the more metrics, the more memory queries may use.
pub fn cache_bytes(
    config: &EngineConfig,
    hot: u64,
    dirty: u64,
    cached: u64,
    available: Option<u64>,
) -> u64 {
    const MIN_EXTENTS: u64 = 5 << 20;
    let collected = hot + dirty;
    let pages = (2 * hot)
        .min(hot + (2 * dirty).max(hot / 3 * 2))
        .saturating_sub(collected)
        .max(config.page_cache_bytes / 10 * 7);
    let of_configured = config.page_cache_bytes / 10 * 3;
    let of_collected = (collected + pages) / 10 * 3;
    let extents = of_configured.max(of_collected).max(MIN_EXTENTS) + config.extent_cache_bytes;
    let wanted = pages + extents;

    let protected = config.memory_protection_bytes;
    match available {
        Some(available) if protected != 0 && available < protected => {
            wanted.min(cached.saturating_sub(protected - available))
        }
        Some(available) if protected != 0 && config.use_all_ram => {
            wanted.max(cached + (available - protected))
        }
        _ => wanted,
    }
}

/// How far the cache may grow while queries read the same extents again and again: 8 times the configured size, but not more
/// than a tenth of the free memory of the system. Nothing when that is not known.
fn max_growth(config: &EngineConfig, available: Option<u64>) -> u64 {
    let free = available.map_or(0, |available| {
        available.saturating_sub(config.memory_protection_bytes)
    });
    (free / 10).min(config.page_cache_bytes.saturating_mul(8))
}

#[cfg(test)]
mod tests {
    use super::super::TierConfig;
    use super::*;

    #[test]
    fn the_cache_gives_way_when_memory_is_short() {
        const MB: u64 = 1_000_000;
        let mut config = EngineConfig::new("", vec![TierConfig::default()]);
        config.memory_protection_bytes = 0;
        config.page_cache_bytes = 100 * MB;
        assert_eq!(cache_bytes(&config, 0, 0, 0, None), 100 * MB);
        config.extent_cache_bytes = 50 * MB;
        assert_eq!(cache_bytes(&config, 0, 0, 0, None), 150 * MB);
        config.extent_cache_bytes = 0;
        // many metrics: two thirds of their pages, and 30% of all for extents
        assert_eq!(cache_bytes(&config, 300 * MB, 0, 0, None), 350 * MB);

        config.memory_protection_bytes = 1000 * MB;
        assert_eq!(
            cache_bytes(&config, 0, 0, 80 * MB, Some(2000 * MB)),
            100 * MB
        );
        assert_eq!(cache_bytes(&config, 0, 0, 80 * MB, Some(970 * MB)), 50 * MB);
        assert_eq!(cache_bytes(&config, 0, 0, 80 * MB, Some(0)), 0);
        config.use_all_ram = true;
        assert_eq!(
            cache_bytes(&config, 0, 0, 80 * MB, Some(2000 * MB)),
            1080 * MB
        );
    }
}
