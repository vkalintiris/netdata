// SPDX-License-Identifier: GPL-3.0-or-later
//! Opening a tier: its lock, and what an earlier run has left.

use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use nd_base::Seconds;
use nd_sys::DirLock;
use tracing::{info, warn};

use super::aging::Aging;
use super::file::{DataFile, FileParts};
use super::live::Registry;
use super::tier::{Counters, TierState};
use super::times::Period;
use super::writer::{Active, Writer};
use super::{EngineConfig, Shared};
use crate::Uuid;
use crate::format::files::remove_unfinished;
use crate::format::recovery::{self, Event, Options, Recovered, target_datafile_size};
use crate::format::{Datafile, Journal, TierDir, recover};
use crate::page::PageType;

/// Fills the registry of a tier.
struct Recovering<'a> {
    registry: &'a Registry,
    clock: Seconds,
}

impl recovery::Registry for Recovering<'_> {
    fn update_every_s(&self, uuid: &Uuid) -> u32 {
        self.registry.update_every(uuid)
    }

    fn expand_retention(&mut self, uuid: &Uuid, first: Seconds, last: Seconds, update_every: u32) {
        let pages = Period::new(first, last);
        self.registry.expand(uuid, pages, update_every, self.clock);
    }
}

/// A file must become too old as a whole before it is deleted, and its index must fit 4 GiB.
const MAX_UNLIMITED_FILE_BYTES: u64 = 256 << 20;
const MAX_FILE_BYTES: u64 = 4 << 30;

fn target_file_bytes(max_disk_bytes: u64) -> u64 {
    let limit = if max_disk_bytes == 0 {
        MAX_UNLIMITED_FILE_BYTES
    } else {
        MAX_FILE_BYTES
    };
    target_datafile_size(max_disk_bytes).min(limit)
}

/// Takes the directory of a tier for this engine. `None` when another engine has it.
pub fn lock_tier(config: &EngineConfig, number: usize) -> io::Result<Option<(TierDir, DirLock)>> {
    let dir = TierDir::of_tier(&config.cache_dir, number, config.direct_io);
    dir.create()?;
    let lock = DirLock::take(dir.path())?;
    if let Some(lock) = &lock
        && let Some(error) = lock.unsupported()
    {
        warn!(
            tier = number,
            "DBENGINE: {} cannot be locked against other daemons: {error}",
            dir.path().display()
        );
    }
    Ok(lock.map(|lock| (dir, lock)))
}

pub fn open_tier(
    shared: &Arc<Shared>,
    number: usize,
    (dir, lock): (TierDir, DirLock),
) -> io::Result<Writer> {
    let started = Instant::now();
    let config = shared.config.tiers.get(number).copied().unwrap_or_default();
    for (path, e) in remove_unfinished(&dir)? {
        warn!(
            tier = number,
            "DBENGINE: cannot remove the unfinished {}: {e}",
            path.display()
        );
    }
    let target_file_bytes = target_file_bytes(config.max_disk_bytes);
    let registry = Registry::default();
    let clock = shared.now_s();
    let options = Options {
        tier: number,
        target_datafile_size: target_file_bytes,
        journal_integrity_check: shared.config.journal_integrity_check,
        now_s: clock,
    };
    let recovered = recover(
        &dir,
        options,
        &mut Recovering {
            registry: &registry,
            clock,
        },
    )?;
    let counters = Arc::new(Counters::default());
    for event in &recovered.events {
        if matches!(event, Event::PairLeftOut(..)) {
            counters.open_errors.fetch_add(1, Relaxed);
        }
        if hides_samples(event) {
            shared.hidden_history.store(true, Relaxed);
        }
        log_event(number, event);
    }

    let Recovered {
        datafiles,
        last_fileno,
        next_transaction_id,
        ..
    } = recovered;
    // the newest pair goes on unless it is indexed
    let last = datafiles
        .last()
        .filter(|file| !file.is_sealed() && file.may_index())
        .map(|file| (file.position, file.journal_position));
    let files: Vec<_> = datafiles
        .into_iter()
        .map(|file| {
            let parts = FileParts {
                fileno: file.fileno,
                data_bytes: file.position,
                journal_bytes: file.journal_position,
                rejected_index_bytes: file.rejected_v2_size,
                may_index: file.may_index(),
                sealed: file
                    .journal_v2
                    .map(|v2| (v2.size, v2.first_time_s, v2.last_time_s)),
                open_pages: file.open_pages,
                samples: file.samples,
            };
            Arc::new(DataFile::new(&dir, number, &counters, parts))
        })
        .collect();
    let active = files.last().zip(last).and_then(|(file, (data, journal))| {
        let opened = Datafile::open(&dir, file.fileno, data)
            .and_then(|data| Ok((data, Journal::open(&dir, file.fileno, journal)?)));
        match opened {
            Ok((data, journal)) => Some(Active {
                file: Arc::clone(file),
                data,
                journal,
            }),
            Err(e) => {
                counters.open_errors.fetch_add(1, Relaxed);
                warn!(
                    tier = number,
                    "DBENGINE: datafile {} takes no more samples: {e}", file.fileno
                );
                None
            }
        }
    });
    info!(
        tier = number,
        "DBENGINE: opened {} datafiles with {} metrics in {} ms",
        files.len(),
        registry.len(),
        started.elapsed().as_millis()
    );

    let page_type = match (number, shared.config.raw_pages) {
        (0, true) => PageType::Array32,
        (0, false) => PageType::Gorilla32,
        _ => PageType::ArrayTier1,
    };
    let tier = TierState::new(
        number,
        config,
        target_file_bytes,
        dir,
        page_type,
        Arc::clone(shared),
        registry,
        files,
        counters,
    );
    Ok(Writer {
        tier: Arc::new(tier),
        active,
        last_fileno,
        next_transaction: next_transaction_id,
        unsure: Vec::new(),
        undeleted: Vec::new(),
        aging: Aging::default(),
        settling: None,
        _lock: lock,
    })
}

/// Whether samples that are on disk are not served in this run because of it, and may be in another one. Damage is not:
/// it is the same at every start.
fn hides_samples(event: &Event) -> bool {
    matches!(
        event,
        Event::PairSetAside(..)
            | Event::PairLeftOut(..)
            | Event::JournalReadFailed(..)
            | Event::JournalV2Unreadable(..)
    )
}

fn log_event(tier: usize, event: &Event) {
    match event {
        Event::JournalV2Written(fileno) => {
            info!(tier, "DBENGINE: indexed datafile {fileno}");
        }
        event => warn!(tier, "DBENGINE: recovery: {event:?}"),
    }
}
