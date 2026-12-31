// SPDX-License-Identifier: GPL-3.0-or-later
//! What the eBPF plugin counted for each process: the page cache, the directory cache, and calls that open and close
//! files. It publishes these in shared memory, for the processes of an interval of its own.

use ebpf_shm::{Header, Process as Row, Segment};

use crate::{table::Table, targets::Targets};

/// Which numbers there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub page_cache: bool,
    pub directory_cache: bool,
    pub calls: bool,
    pub failed_calls: bool,
}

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

/// The sums of a target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub page_cache: PageCache,
    pub directory_cache: DirectoryCache,
    pub calls: Calls,
}

/// Counters, but for the ratio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageCache {
    pub hits: i64,
    pub misses: i64,
    pub dirty: i64,
    now: (i64, i64),
}

impl PageCache {
    /// Accesses in the last interval that found the page, in percent.
    pub fn ratio(&self) -> i64 {
        let (hits, misses) = self.now;
        let (hits, misses) = (hits.max(0), misses.max(0));
        if misses == 0 {
            100
        } else {
            hits.saturating_mul(100) / hits.saturating_add(misses)
        }
    }
}

/// Of the last interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirectoryCache {
    pub references: u64,
    pub slow: u64,
    pub not_found: u64,
}

impl DirectoryCache {
    pub fn ratio(&self) -> u64 {
        let found = self.references.saturating_sub(self.not_found);
        found
            .saturating_mul(100)
            .checked_div(self.references)
            .unwrap_or(0)
    }
}

/// Counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Calls {
    pub opened: u64,
    pub closed: u64,
    pub open_failed: u64,
    pub close_failed: u64,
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
mod tests;
