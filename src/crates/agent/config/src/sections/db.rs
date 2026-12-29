// SPDX-License-Identifier: GPL-3.0-or-later
//! `[db]`. The replication options of the section belong to streaming.

use std::path::{Path, PathBuf};

use nd_base::{DbMode, STORAGE_TIERS};

use super::profile::ProfileDefaults;
use crate::{Config, Facts, OnDemand};

const SECTION: &str = "db";

const UPDATE_EVERY_MAX: i64 = 3600;
const HISTORY_DEFAULT: i64 = 3600;
const HISTORY_MAX: i64 = 86400 * 365;
/// The stored samples that fill a memory page.
const SAMPLES_PER_PAGE: i64 = 1024;

const PAGE_CACHE_DEFAULT_MIB: i64 = 32;
const PAGE_CACHE_MIN_MIB: i64 = 8;
const PAGES_PER_EXTENT_MAX: i64 = 109;
const TIER_DISK_DEFAULT_MIB: u64 = 1024;
const TIER_DISK_MIN_MIB: u64 = 25;
const DAY: i64 = 86400;
const TIER_RETENTION: [i64; STORAGE_TIERS] = [14 * DAY, 90 * DAY, 730 * DAY, 730 * DAY, 730 * DAY];
const TIER_GROUPING_DEFAULT: i64 = 60;

/// How collected samples are written by tier 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageType {
    Gorilla,
    Raw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backfill {
    None,
    Full,
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Db {
    pub update_every: i64,
    pub mode: DbMode,
    /// Samples kept per metric by the modes without dbengine.
    pub history_entries: i64,
    /// Memory deduplication.
    pub ksm: OnDemand,
    pub cleanup_orphan_hosts_seconds: i64,
    /// Zero keeps ephemeral hosts.
    pub cleanup_ephemeral_hosts_seconds: i64,
    pub cleanup_obsolete_charts_seconds: i64,
    /// Missed collections after which a gap is stored.
    pub gap_when_lost_iterations_above: i64,
    pub page_type: PageType,
    pub page_cache_mib: u64,
    pub extent_cache_mib: u64,
    pub journal_integrity_check: bool,
}

/// The samples the mode can really keep; ram mode fills whole pages.
fn align_entries(mode: DbMode, entries: i64) -> i64 {
    let entries = entries.clamp(5, HISTORY_MAX);
    if mode == DbMode::Ram {
        (entries + SAMPLES_PER_PAGE - 1) / SAMPLES_PER_PAGE * SAMPLES_PER_PAGE
    } else {
        entries
    }
}

/// A duration that is raised to `min`, writing back.
fn at_least(config: &Config, name: &str, default: i64, min: i64) -> i64 {
    let value = config.get_duration_seconds(SECTION, name, default);
    if value >= min {
        return value;
    }
    tracing::info!("The \"{name}\" option was set to {min} seconds.");
    config.set_duration_seconds(SECTION, name, min);
    min
}

/// A size in MiB, raised to `min`. A value too large to be meant is no limit of ours.
fn mib_at_least(config: &Config, name: &str, default: i64, min: i64) -> u64 {
    let value = config.get_size_mib(SECTION, name, default as u64);
    if value >= min as u64 {
        return value;
    }
    tracing::error!("Invalid '{name}' = {value}MiB given. Defaulting to {min}MiB.");
    config.set_size_mib(SECTION, name, min as u64);
    min as u64
}

pub fn load(config: &Config, profile: &ProfileDefaults) -> Db {
    let wanted = config.get_duration_seconds(SECTION, "update every", profile.update_every);
    let update_every = wanted.clamp(1, UPDATE_EVERY_MAX);
    if update_every != wanted {
        tracing::warn!("[db].update every changed from {wanted} to {update_every}");
        config.set_duration_seconds(SECTION, "update every", update_every);
    }

    let name = config.get(SECTION, "db", DbMode::DbEngine.name());
    let mode = DbMode::from_name(&name);
    if name != mode.name() {
        tracing::error!(
            "Invalid memory mode '{name}' given. Using '{}'",
            mode.name()
        );
        config.set(SECTION, "db", mode.name());
    }

    let mut history_entries = HISTORY_DEFAULT;
    if matches!(mode, DbMode::Ram | DbMode::Alloc) {
        let default = align_entries(mode, HISTORY_DEFAULT);
        let wanted = config.get_duration_seconds(SECTION, "retention", default);
        history_entries = align_entries(mode, wanted);
        if history_entries != wanted {
            config.set_duration_seconds(SECTION, "retention", history_entries);
        }
    }

    let ksm = config.get_on_demand(SECTION, "memory deduplication (ksm)", OnDemand::Auto);

    let orphan = at_least(config, "cleanup orphan hosts after", 3600, 10);
    let mut ephemeral = config.get_duration_seconds(SECTION, "cleanup ephemeral hosts after", 0);
    if ephemeral != 0 && ephemeral < orphan {
        ephemeral = orphan;
        config.set_duration_seconds(SECTION, "cleanup ephemeral hosts after", ephemeral);
    }
    let obsolete = at_least(config, "cleanup obsolete charts after", 3600, 10);

    let mut gap = config.get_number(SECTION, "gap when lost iterations above", 1);
    if gap < 1 {
        gap = 1;
        config.set_number(SECTION, "gap when lost iterations above", gap);
    }

    let page_type = match config
        .get(SECTION, "dbengine page type", "gorilla")
        .as_str()
    {
        "gorilla" => PageType::Gorilla,
        "raw" => PageType::Raw,
        other => {
            tracing::error!("Invalid dbengine page type '{other}' given. Defaulting to 'raw'.");
            PageType::Raw
        }
    };

    let page_cache_mib = mib_at_least(
        config,
        "dbengine page cache size",
        PAGE_CACHE_DEFAULT_MIB,
        PAGE_CACHE_MIN_MIB,
    );
    let extent_cache_mib = config.get_size_mib(SECTION, "dbengine extent cache size", 0);
    let journal_integrity_check =
        config.get_bool(SECTION, "dbengine enable journal integrity check", false);

    Db {
        update_every,
        mode,
        history_entries,
        ksm,
        cleanup_orphan_hosts_seconds: orphan,
        cleanup_ephemeral_hosts_seconds: ephemeral,
        cleanup_obsolete_charts_seconds: obsolete,
        gap_when_lost_iterations_above: gap.saturating_add(2),
        page_type,
        page_cache_mib,
        extent_cache_mib,
        journal_integrity_check,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tier {
    pub path: PathBuf,
    /// Samples of the previous tier that make one of this tier; for tier 0, the update every.
    pub grouping: i64,
    /// Zero for no limit.
    pub disk_space_mib: u64,
    /// Zero for no limit.
    pub retention_seconds: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dbengine {
    pub use_all_ram_for_caches: bool,
    /// Bytes of RAM to leave free; zero disables the protection.
    pub out_of_memory_protection: u64,
    pub use_direct_io: bool,
    pub journal_v2_unmount_seconds: i64,
    pub pages_per_extent: u32,
    pub backfill: Backfill,
    pub tiers: Vec<Tier>,
}

/// A tenth of the RAM and at most 5 GiB; none when the memory is unknown.
fn default_protection(facts: &Facts) -> u64 {
    facts
        .memory
        .filter(|m| m.total > m.available)
        .map_or(0, |m| (m.total / 10).min(5 * 1024 * 1024 * 1024))
}

/// The dbengine settings, for an agent that runs dbengine: its mode is [`DbMode::DbEngine`], or
/// [`Config::stream_needs_dbengine`].
///
/// `legacy_disk_space` is what [`crate::apply_compat_moves`] returned.
pub fn dbengine(
    config: &Config,
    facts: &Facts,
    profile: &ProfileDefaults,
    update_every: i64,
    cache_dir: &Path,
    legacy_disk_space: bool,
) -> Dbengine {
    let mut protection = default_protection(facts);
    let mut use_all_ram = false;
    if protection != 0 {
        use_all_ram = config.get_bool(SECTION, "dbengine use all ram for caches", false);
        protection =
            config.get_size_bytes(SECTION, "dbengine out of memory protection", protection);
    } else {
        tracing::warn!(
            "DBENGINE memory protection is disabled because Netdata could not detect system memory size."
        );
    }

    let use_direct_io = config.get_bool(SECTION, "dbengine use direct io", true);
    let unmount = config.get_duration_seconds(
        SECTION,
        "dbengine journal v2 unmount time",
        profile.journal_v2_unmount_seconds,
    );

    let max = PAGES_PER_EXTENT_MAX;
    let mut pages = config.get_number(SECTION, "dbengine pages per extent", max);
    if !(1..=max).contains(&pages) {
        tracing::warn!("Invalid dbengine pages per extent {pages} given. Using {max}.");
        pages = max;
        config.set_number(SECTION, "dbengine pages per extent", max);
    }

    let count = config.get_number_range(
        SECTION,
        "storage tiers",
        profile.storage_tiers as i64,
        1,
        STORAGE_TIERS as i64,
    ) as usize;

    let exists =
        |tier: usize, what: &str| config.exists(SECTION, &format!("dbengine tier {tier} {what}"));
    let new_defaults = !legacy_disk_space
        && (1..STORAGE_TIERS)
            .all(|t| !exists(t, "update every iterations") && !exists(t, "retention size"));

    let backfill = match config
        .get(SECTION, "dbengine tier backfill", "new")
        .as_str()
    {
        "new" => Backfill::New,
        "full" => Backfill::Full,
        "none" => Backfill::None,
        other => {
            tracing::warn!("DBENGINE: unknown backfill value '{other}', assuming 'new'");
            config.set(SECTION, "dbengine tier backfill", "new");
            Backfill::New
        }
    };

    // the update every of the last tier must fit in int32 seconds, with every tier at least doubling
    let grouping_max = i64::from(i32::MAX) / update_every.max(1);
    let mut grouping = vec![update_every];
    let mut product = 1i64;
    for tier in 1..count {
        let name = format!("dbengine tier {tier} update every iterations");
        let wanted = config.get_number(SECTION, &name, TIER_GROUPING_DEFAULT);
        let limit = grouping_max / product.saturating_mul(1 << (count - 1 - tier));
        let iterations = wanted.min(limit).max(2);
        if iterations != wanted {
            tracing::warn!("'{name}' = {wanted} is out of range. Assuming {iterations}.");
            config.set_number(SECTION, &name, iterations);
        }
        grouping.push(iterations);
        product = product.saturating_mul(iterations);
    }

    let name = "dbengine tier 0 retention size";
    let mut tier0_disk = config.get_size_mib(SECTION, name, TIER_DISK_DEFAULT_MIB);
    if tier0_disk != 0 && tier0_disk < TIER_DISK_MIN_MIB {
        tracing::error!(
            "Invalid disk space {tier0_disk} for tier 0 given. Defaulting to {TIER_DISK_MIN_MIB}."
        );
        tier0_disk = TIER_DISK_MIN_MIB;
        config.set_size_mib(SECTION, name, tier0_disk);
    }

    let tiers = grouping
        .into_iter()
        .zip(TIER_RETENTION)
        .enumerate()
        .map(|(tier, (grouping, retention))| {
            let directory = match tier {
                0 => "dbengine".to_string(),
                _ => format!("dbengine-tier{tier}"),
            };
            let disk = if tier == 0 {
                tier0_disk
            } else {
                TIER_DISK_DEFAULT_MIB
            };
            Tier {
                path: cache_dir.join(directory),
                grouping,
                disk_space_mib: config.get_size_mib(
                    SECTION,
                    &format!("dbengine tier {tier} retention size"),
                    disk,
                ),
                retention_seconds: config.get_duration_days(
                    SECTION,
                    &format!("dbengine tier {tier} retention time"),
                    if new_defaults { retention } else { 0 },
                ),
            }
        })
        .collect();

    Dbengine {
        use_all_ram_for_caches: use_all_ram && protection != 0,
        out_of_memory_protection: protection,
        use_direct_io,
        journal_v2_unmount_seconds: unmount,
        pages_per_extent: pages as u32,
        backfill,
        tiers,
    }
}
