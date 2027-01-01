// SPDX-License-Identifier: GPL-3.0-or-later
//! Adds what the eBPF plugin published to the targets.

use ebpf_shm::{Header, Process as Row, Segment};

use super::{Available, DirectoryCache, Totals};
use crate::{table::Table, targets::Targets};

impl Available {
    fn of(header: &Header) -> Self {
        Self {
            page_cache: header.has_page_cache(),
            directory_cache: header.has_directory_cache(),
            calls: header.has_files(),
            failed_calls: header.has_file_errors(),
        }
    }
}

/// What of the numbers of a process was already added to its target. An interval of the eBPF plugin can last for many
/// of ours.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    page_cache: Option<(u64, [u8; 32])>,
    directory_cache: u64,
    calls: u64,
}

pub struct Ebpf {
    segment: Segment<Row>,
}

impl Ebpf {
    pub fn new() -> Self {
        Self {
            segment: Segment::system(),
        }
    }

    /// Adds what is new to the targets of the applications.
    pub fn update(&mut self, table: &mut Table, apps: &mut Targets) -> Available {
        for target in apps.iter_mut() {
            target.usage.ebpf.page_cache.now = (0, 0);
            target.usage.ebpf.directory_cache = DirectoryCache::default();
        }
        let Some(published) = self.segment.refresh() else {
            return Available::default();
        };
        let available = Available::of(&published.header);
        for process in table.iter_mut() {
            let Some(row) = published.process(process.id) else {
                continue;
            };
            let target = process.member.app.and_then(|id| apps.get_mut(id));
            if let Some(target) = target {
                add(&mut target.usage.ebpf, &mut process.ebpf, row, available);
            }
        }
        available
    }
}

fn add(totals: &mut Totals, seen: &mut Seen, row: &Row, available: Available) {
    if available.page_cache {
        let new = &row.page_cache;
        let interval = (new.ct, new.ends);
        // some versions do not change the first number with each interval
        if new.ct != 0 && seen.page_cache.replace(interval) != Some(interval) {
            let sum = &mut totals.page_cache;
            sum.hits = sum.hits.wrapping_add(new.hits);
            sum.misses = sum.misses.wrapping_add(new.misses);
            sum.dirty = sum.dirty.wrapping_add(new.dirty);
            sum.now = (
                sum.now.0.wrapping_add(new.hits),
                sum.now.1.wrapping_add(new.misses),
            );
        }
    }
    let new = &row.directory_cache;
    if available.directory_cache && new.ct != 0 && new.ct != seen.directory_cache {
        seen.directory_cache = new.ct;
        let sum = &mut totals.directory_cache;
        let add = |sum: &mut u64, now: u64, before: u64| {
            *sum = sum.saturating_add(now.saturating_sub(before));
        };
        add(&mut sum.references, new.now.all, new.before.all);
        add(&mut sum.slow, new.now.slow, new.before.slow);
        add(&mut sum.not_found, new.now.not_found, new.before.not_found);
    }
    let new = &row.files;
    if available.calls && new.ct > seen.calls {
        seen.calls = new.ct;
        let sum = &mut totals.calls;
        sum.opened += u64::from(new.opened);
        sum.closed += u64::from(new.closed);
        if available.failed_calls {
            sum.open_failed += u64::from(new.open_failed);
            sum.close_failed += u64::from(new.close_failed);
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
