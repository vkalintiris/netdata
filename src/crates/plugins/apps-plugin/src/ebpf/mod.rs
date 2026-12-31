// SPDX-License-Identifier: GPL-3.0-or-later
//! What the eBPF plugin counted for each process: the page cache, the directory cache, and calls that open and close
//! files. It publishes these in shared memory, for the processes of an interval of its own.

use crate::{table::Table, targets::Targets};

mod layout;
mod segment;

use layout::{CACHESTAT, Cachestat, DCSTAT, FD, FD_ERRORS, Row};
use segment::Segment;

/// Which numbers there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub page_cache: bool,
    pub directory_cache: bool,
    pub calls: bool,
    pub failed_calls: bool,
}

impl Available {
    fn of(flags: u32) -> Self {
        let calls = flags & FD != 0;
        Self {
            page_cache: flags & CACHESTAT != 0,
            directory_cache: flags & DCSTAT != 0,
            calls,
            failed_calls: calls && flags & FD_ERRORS != 0,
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
    segment: Segment,
}

impl Ebpf {
    pub fn new() -> Self {
        Self {
            segment: Segment::system(),
        }
    }

    /// Adds what is new to the targets of the applications. `now` is the monotonic clock in microseconds.
    pub fn update(
        &mut self,
        table: &mut Table,
        apps: &mut Targets,
        now: impl Fn() -> u64,
    ) -> Available {
        for target in apps.iter_mut() {
            target.usage.ebpf.page_cache.now = (0, 0);
            target.usage.ebpf.directory_cache = DirectoryCache::default();
        }
        let Some(published) = self.segment.refresh(now) else {
            return Available::default();
        };
        let available = Available::of(published.header.flags);
        for process in table.iter_mut() {
            let Some(row) = published.row(process.id) else {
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
        let Cachestat {
            ct,
            dirty,
            hit,
            miss,
            ends,
        } = row.cachestat;
        // some versions do not change the first number with each interval
        if ct != 0 && seen.page_cache.replace((ct, ends)) != Some((ct, ends)) {
            let sum = &mut totals.page_cache;
            sum.hits = sum.hits.wrapping_add(hit);
            sum.misses = sum.misses.wrapping_add(miss);
            sum.dirty = sum.dirty.wrapping_add(dirty);
            sum.now = (sum.now.0.wrapping_add(hit), sum.now.1.wrapping_add(miss));
        }
    }
    if available.directory_cache && row.dc.ct != 0 && row.dc.ct != seen.directory_cache {
        seen.directory_cache = row.dc.ct;
        let [references, slow, not_found] = row.dc.current;
        let [references_before, slow_before, not_found_before] = row.dc.previous;
        let sum = &mut totals.directory_cache;
        sum.references = sum
            .references
            .saturating_add(references.saturating_sub(references_before));
        sum.slow = sum.slow.saturating_add(slow.saturating_sub(slow_before));
        sum.not_found = sum
            .not_found
            .saturating_add(not_found.saturating_sub(not_found_before));
    }
    if available.calls && row.fd.ct > seen.calls {
        seen.calls = row.fd.ct;
        let sum = &mut totals.calls;
        sum.opened += u64::from(row.fd.open);
        sum.closed += u64::from(row.fd.close);
        if available.failed_calls {
            sum.open_failed += u64::from(row.fd.open_errors);
            sum.close_failed += u64::from(row.fd.close_errors);
        }
    }
}

#[cfg(test)]
mod tests;
