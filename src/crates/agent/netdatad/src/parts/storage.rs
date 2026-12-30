// SPDX-License-Identifier: GPL-3.0-or-later
//! Storage of samples: `nd-dbengine`, and `nd-memdb` for `[db] db = ram, alloc, none`.
//!
//! - Needs: `[db]`, the cache directory, the limits of memory of the profile. Nothing of other parts.
//! - Gives: the tiers of the hosts, whether a metric has samples, and the rotation of a tier, which contexts have to hear.
//! - Runs: the engine recovers its files before [`start`] returns. Its writers, readers and maintenance are threads of its
//!   own.
//! - Start: before the metadata and the model. A tier 0 that does not open is fatal. Without a higher tier the daemon goes
//!   on.
//! - Stop: [`Step::Storage`] stores the open pages. By then the model has closed all its metrics, so nothing is collected.
//!   A disk that does not answer is given up after a minute, so that the metadata still has its time.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use nd_base::DbMode;
use nd_config::sections::db::{self, Backfill, Dbengine, PageType};
use nd_contexts::Catalogue;
use nd_dbengine::{Engine, EngineConfig, TierConfig};
use nd_log::fatal;
use nd_memdb::{MemTier, MemoryMode};
use nd_metadata::{DimensionData, DimensionRetention};
use nd_model::{Chart, HostTier};
use nd_storage::Tier;
use parking_lot::Mutex;
use tracing::error;
use uuid::Uuid;

use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::StatusFile;

const MIB: u64 = 1 << 20;
/// C raises a smaller limit of any tier to this (`RRDENG_MIN_DISK_SPACE_MB`).
const MIN_DISK_MIB: u64 = 25;
/// For a disk that takes nothing at the stop. One that gets on has all the time there is.
const PATIENCE: Duration = Duration::from_secs(30);
/// What the steps after this one need of that time.
const FOR_THE_REST: Duration = Duration::from_secs(15);

/// What makes the ring of a host in memory: the mode, the entries and the interval.
type Ring = (MemoryMode, u32, u32);

type Listener = Arc<OnceLock<Weak<Catalogue<Chart>>>>;

pub struct Joined {
    /// The mode of the hosts of this daemon.
    pub mode: DbMode,
    /// How many samples a memory engine keeps for each dimension.
    pub history: u32,
    pub backfill: Backfill,
    /// The tiers of the hosts of this daemon, highest resolution first.
    pub tiers: Box<[HostTier]>,
    /// For the pages of whole series, which PromQL reads.
    pub engine: Option<Arc<Engine>>,
    /// Of tier 0 on disk, in MiB.
    pub disk_quota: u64,
    /// The caches leave memory for others.
    pub leaves_memory: bool,
    listener: Listener,
    keeps_rows: AtomicBool,
    groupings: Vec<u32>,
    /// Those of children, which can want other rings than this daemon. All that want the same share one engine.
    rings: Mutex<Vec<(Ring, Arc<dyn Tier>)>>,
}

/// `None` for dbengine.
fn memory_mode(mode: DbMode) -> Option<MemoryMode> {
    match mode {
        DbMode::DbEngine => None,
        DbMode::None => Some(MemoryMode::None),
        DbMode::Ram => Some(MemoryMode::Ram),
        DbMode::Alloc => Some(MemoryMode::Alloc),
    }
}

/// What is stored of a dimension, for the clean-up of the metadata.
struct Retained {
    tiers: Box<[HostTier]>,
    otherwise: DimensionRetention,
}

impl DimensionData for Retained {
    fn retention(&self, id: Uuid) -> DimensionRetention {
        // an engine knows a metric that has samples, and one that somebody holds
        let is_known = |tier: &HostTier| tier.engine.metric(&id).is_some();
        if self.tiers.iter().any(is_known) {
            DimensionRetention::Stored
        } else {
            self.otherwise
        }
    }
}

impl Joined {
    /// The tiers of a child. `history` is the number of samples for modes in memory. The higher tiers are on disk whenever
    /// dbengine runs.
    pub fn tiers_of_child(&self, mode: DbMode, history: u32, update_every: u32) -> Box<[HostTier]> {
        if mode == self.mode && (mode == DbMode::DbEngine || history == self.history) {
            return self.tiers.clone();
        }
        let memory = memory_mode(mode).map(|mode| {
            let wanted = (mode, history, update_every);
            let mut rings = self.rings.lock();
            if let Some((_, tier)) = rings.iter().find(|(ring, _)| *ring == wanted) {
                return tier.clone();
            }
            let tier: Arc<dyn Tier> = Arc::new(MemTier::new(mode, history, update_every));
            rings.push((wanted, tier.clone()));
            tier
        });
        let engine = self.engine.as_deref();
        tiers(memory, engine.map(|engine| (engine, &*self.groupings))).collect()
    }

    /// Whether samples are on disk that dbengine does not serve in this run.
    pub fn hides_history(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|engine| engine.hides_history())
    }

    /// For the clean-up of the metadata.
    pub fn retained(&self, cache: &Path) -> Arc<dyn DimensionData> {
        let has_engine = |tier: &HostTier| tier.engine.mode() == DbMode::DbEngine;
        let otherwise = if self.hides_history() {
            // the engine cannot tell what is gone, so nothing is
            DimensionRetention::Stored
        } else if self.tiers.iter().any(has_engine) {
            DimensionRetention::Gone
        } else if cache.join("dbengine").exists() {
            // the daemon may run with dbengine again
            DimensionRetention::Stored
        } else {
            DimensionRetention::NoEngine
        };
        // Also tier 0 on disk, which is none of ours when memory takes its place: children may have written it.
        let finest = self.engine.as_ref().and_then(|engine| engine.tier(0));
        let finest = finest.map(|engine| HostTier {
            engine,
            grouping: 1,
        });
        let keeps = otherwise == DimensionRetention::Stored;
        self.keeps_rows.store(keeps, Ordering::Relaxed);
        Arc::new(Retained {
            tiers: self.tiers.iter().cloned().chain(finest).collect(),
            otherwise,
        })
    }

    /// Whether the clean-up keeps what has no samples. As [`retained`](Self::retained) found it.
    pub fn keeps_rows(&self) -> bool {
        self.keeps_rows.load(Ordering::Relaxed)
    }

    /// Whether the contexts must remember what a chart without samples was: its rows may stay, or no dbengine tier can
    /// tell that a chart which comes late had none.
    pub fn keeps_identities(&self) -> bool {
        let has_engine = |tier: &HostTier| tier.engine.mode() == DbMode::DbEngine;
        self.keeps_rows() || !self.tiers.iter().any(has_engine)
    }

    /// Tells the contexts when old samples were dropped.
    pub fn tell(&self, contexts: &Arc<Catalogue<Chart>>) {
        // there is one catalogue
        let _ = self.listener.set(Arc::downgrade(contexts));
    }
}

/// The limits of the tiers. Zero in netdata.conf is no limit, which is `None` for a time.
fn limits(options: &Dbengine) -> Vec<TierConfig> {
    options
        .tiers
        .iter()
        .map(|tier| TierConfig {
            max_disk_bytes: match tier.disk_space_mib {
                0 => 0,
                size => size.max(MIN_DISK_MIB).saturating_mul(MIB),
            },
            max_retention: Some(tier.retention_seconds).filter(|s| *s > 0),
        })
        .collect()
}

fn engine_config(settings: &Settings, options: &Dbengine, listener: Listener) -> EngineConfig {
    let db = &settings.db;
    EngineConfig {
        page_cache_bytes: db.page_cache_mib.saturating_mul(MIB),
        extent_cache_bytes: db.extent_cache_mib.saturating_mul(MIB),
        use_all_ram: options.use_all_ram_for_caches,
        memory_protection_bytes: options.out_of_memory_protection,
        direct_io: options.use_direct_io,
        pages_per_extent: usize::try_from(options.pages_per_extent).unwrap_or(1),
        raw_pages: db.page_type == PageType::Raw,
        journal_integrity_check: db.journal_integrity_check,
        on_rotation: Some(Arc::new(move |_| {
            if let Some(contexts) = listener.get().and_then(Weak::upgrade) {
                contexts.rotated(None);
            }
        })),
        ..EngineConfig::new(&settings.directories.cache, limits(options))
    }
}

/// How many points of tier 0 make one of each tier.
fn groupings(options: &Dbengine) -> Vec<u32> {
    let mut all = vec![1u32];
    for tier in options.tiers.iter().skip(1) {
        let last = all.last().copied().unwrap_or(1);
        let grouping = u32::try_from(tier.grouping).unwrap_or(u32::MAX);
        all.push(last.saturating_mul(grouping));
    }
    all
}

/// The tiers of a host whose tier 0 is `memory`, or the engine if there is none.
fn tiers(
    memory: Option<Arc<dyn Tier>>,
    engine: Option<(&Engine, &[u32])>,
) -> impl Iterator<Item = HostTier> {
    let on_disk = engine.into_iter().flat_map(|(engine, groupings)| {
        let tier = |(number, &grouping)| {
            let engine = engine.tier(number)?;
            Some(HostTier { engine, grouping })
        };
        groupings.iter().enumerate().filter_map(tier)
    });
    let has_memory = memory.is_some();
    let finest = memory.map(|engine| HostTier {
        engine,
        grouping: 1,
    });
    finest
        .into_iter()
        .chain(on_disk.skip(usize::from(has_memory)))
}

pub async fn start(parts: &mut Parts, settings: &Arc<Settings>, status: &StatusFile) -> Joined {
    let mode = settings.db.mode;
    let listener = Listener::default();
    let options =
        (mode == DbMode::DbEngine || settings.stream.stream_needs_dbengine()).then(|| {
            db::dbengine(
                &settings.config,
                &settings.facts,
                &settings.defaults,
                settings.db.update_every,
                &settings.directories.cache,
                settings.legacy_disk_space,
            )
        });
    let engine = match &options {
        Some(options) => {
            let config = engine_config(settings, options, listener.clone());
            match tokio::task::spawn_blocking(move || Engine::open(config)).await {
                Ok(Ok(engine)) => {
                    // the daemon collects without them, but nobody should learn it from a missing year of history
                    for missing in engine.missing_tiers() {
                        error!(
                            "DBENGINE: tier {} is not used until the next start, cannot open '{}': {}",
                            missing.tier,
                            missing.path.display(),
                            missing.reason
                        );
                    }
                    Some(Arc::new(engine))
                }
                Ok(Err(e)) => fatal!("DBENGINE: cannot start: {e}"),
                Err(_) => fatal!("the start of dbengine panicked"),
            }
        }
        None => None,
    };

    let memory = memory_mode(mode).map(|mode| {
        let every = u32::try_from(settings.db.update_every).unwrap_or(1);
        let wanted = settings.db.history_entries;
        let tier = MemTier::new(mode, mode.ring_entries(wanted), every);
        Arc::new(tier) as Arc<dyn Tier>
    });
    let groupings = options.as_ref().map(groupings).unwrap_or_default();
    let tiers: Box<[HostTier]> = tiers(
        memory,
        engine.as_deref().map(|engine| (engine, &*groupings)),
    )
    .collect();

    let disk_quota = options
        .as_ref()
        .and_then(|options| options.tiers.first())
        .map_or(0, |tier| tier.disk_space_mib);
    status.tell(|now| {
        now.db_mode = mode.name();
        now.db_tiers = tiers.len() as u64;
        now.oom_protection = options.as_ref().map_or(0, |o| o.out_of_memory_protection);
    });
    if let Some(engine) = engine.clone() {
        parts.on_stop_with_time(Step::Storage, "dbengine", move |left| {
            // the engine logs what it gives up
            engine.shutdown_while_writing(PATIENCE, left.saturating_sub(FOR_THE_REST));
        });
    }
    Joined {
        mode,
        history: u32::try_from(settings.db.history_entries).unwrap_or(u32::MAX),
        leaves_memory: options
            .as_ref()
            .is_some_and(|options| options.out_of_memory_protection > 0),
        backfill: options.map_or(Backfill::New, |options| options.backfill),
        tiers,
        engine,
        disk_quota,
        listener,
        keeps_rows: AtomicBool::new(false),
        groupings,
        rings: Mutex::default(),
    }
}

#[cfg(test)]
mod tests {
    use nd_config::sections::profile;
    use nd_config::{Config, Facts, Memory};

    use super::*;

    #[test]
    fn samples_in_tier_0_on_disk_keep_a_dimension_of_a_daemon_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let config = EngineConfig {
            direct_io: false,
            ..EngineConfig::new(dir.path(), vec![TierConfig::default(); 2])
        };
        let engine = Arc::new(Engine::open(config).unwrap());
        let memory: Arc<dyn Tier> = Arc::new(MemTier::new(MemoryMode::Ram, 1024, 1));
        let joined = Joined {
            mode: DbMode::Ram,
            history: 1024,
            backfill: Backfill::New,
            tiers: tiers(Some(memory), Some((&engine, &[1, 60]))).collect(),
            engine: Some(engine.clone()),
            disk_quota: 0,
            leaves_memory: false,
            listener: Listener::default(),
            keeps_rows: AtomicBool::new(false),
            groupings: Vec::new(),
            rings: Mutex::default(),
        };
        let id = Uuid::from_u128(7);
        let answer = || joined.retained(dir.path()).retention(id);
        assert_eq!(answer(), DimensionRetention::Gone);
        let _held = engine.tier(0).unwrap().metric_or_create(&id, 1, 0);
        assert_eq!(answer(), DimensionRetention::Stored);
    }

    #[test]
    fn what_no_engine_knows_depends_on_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let memory: Arc<dyn Tier> = Arc::new(MemTier::new(MemoryMode::Alloc, 100, 1));
        let joined = Joined {
            mode: DbMode::Alloc,
            history: 100,
            backfill: Backfill::New,
            tiers: tiers(Some(memory.clone()), None).collect(),
            engine: None,
            disk_quota: 0,
            leaves_memory: false,
            listener: Listener::default(),
            keeps_rows: AtomicBool::new(false),
            groupings: Vec::new(),
            rings: Mutex::default(),
        };
        let id = Uuid::from_u128(7);
        let answer = |id| joined.retained(dir.path()).retention(id);
        assert_eq!(answer(id), DimensionRetention::NoEngine);
        let held = memory.metric_or_create(&id, 1, 100);
        assert_eq!(answer(id), DimensionRetention::Stored);
        drop(held);
        assert_eq!(answer(id), DimensionRetention::NoEngine);
        // a chart that comes later than the others still finds what it was
        assert!(joined.keeps_identities());
        std::fs::create_dir(dir.path().join("dbengine")).unwrap();
        assert_eq!(answer(id), DimensionRetention::Stored);
    }

    /// The options as the daemon reads them, with these lines in `[db]`.
    fn options(lines: &[(&str, &str)], legacy_disk_space: bool) -> Dbengine {
        let config = Config::new();
        for (name, value) in lines {
            config.set("db", name, value);
        }
        // the size of the machine decides the defaults
        let facts = Facts {
            system_cpus: 16,
            cpuset_cpus: None,
            memory: Some(Memory {
                total: 100 << 30,
                available: 50 << 30,
            }),
            ..nd_config::linux::gather(crate::built::paths())
        };
        let profile = profile::detect(&config, &facts).defaults();
        let cache = Path::new("/nonexistent");
        db::dbengine(&config, &facts, &profile, 1, cache, legacy_disk_space)
    }

    const DAY: i64 = 86400;

    fn days(lines: &[(&str, &str)], legacy_disk_space: bool) -> Vec<Option<i64>> {
        limits(&options(lines, legacy_disk_space))
            .iter()
            .map(|tier| tier.max_retention.map(|s| s / DAY))
            .collect()
    }

    #[test]
    fn the_limits_of_time_are_dropped_when_sizes_or_iterations_are_given() {
        let usual = [Some(14), Some(90), Some(730)];
        assert_eq!(days(&[], false), usual);
        assert_eq!(days(&[], true), [None; 3]);
        // tier 0 has no part in it
        assert_eq!(
            days(&[("dbengine tier 0 retention size", "2GiB")], false),
            usual
        );
        for tier in 1..=4 {
            for (what, value) in [
                ("retention size", "512MiB"),
                ("update every iterations", "30"),
            ] {
                let name = format!("dbengine tier {tier} {what}");
                assert_eq!(days(&[(&name, value)], false), [None; 3], "{name}");
            }
        }
        // a time that the user gives counts always
        let given = [
            ("dbengine tier 1 retention size", "512MiB"),
            ("dbengine tier 2 retention time", "1y"),
        ];
        assert_eq!(days(&given, false), [None, None, Some(365)]);
        let unlimited = [("dbengine tier 0 retention time", "0")];
        assert_eq!(days(&unlimited, false), [None, Some(90), Some(730)]);
    }

    #[test]
    fn the_sizes_have_defaults_and_a_least_value() {
        let mib = |lines: &[(&str, &str)]| -> Vec<u64> {
            limits(&options(lines, false))
                .iter()
                .map(|tier| tier.max_disk_bytes / MIB)
                .collect()
        };
        assert_eq!(mib(&[]), [1024, 1024, 1024]);
        for (given, used) in [("0", 0), ("1MiB", 25), ("25MiB", 25), ("300MiB", 300)] {
            assert_eq!(mib(&[("dbengine tier 0 retention size", given)])[0], used);
            assert_eq!(mib(&[("dbengine tier 1 retention size", given)])[1], used);
        }
    }

    #[test]
    fn a_part_of_the_memory_stays_free() {
        assert_eq!(options(&[], false).out_of_memory_protection, 5 << 30);
        let given = [("dbengine out of memory protection", "1GiB")];
        assert_eq!(options(&given, false).out_of_memory_protection, 1 << 30);
    }

    #[test]
    fn memory_takes_the_place_of_the_finest_tier_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let config = EngineConfig {
            direct_io: false,
            ..EngineConfig::new(dir.path(), vec![TierConfig::default(); 3])
        };
        let engine = Engine::open(config).unwrap();
        let of = |memory| -> Vec<(DbMode, u32)> {
            tiers(memory, Some((&engine, &[1, 60, 3600])))
                .map(|tier| (tier.engine.mode(), tier.grouping))
                .collect()
        };
        let disk = DbMode::DbEngine;
        assert_eq!(of(None), [(disk, 1), (disk, 60), (disk, 3600)]);
        let memory = MemTier::new(MemoryMode::Ram, 1024, 1);
        let mixed = of(Some(Arc::new(memory)));
        assert_eq!(mixed, [(DbMode::Ram, 1), (disk, 60), (disk, 3600)]);
    }
}
