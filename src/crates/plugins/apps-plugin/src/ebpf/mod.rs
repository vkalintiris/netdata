// SPDX-License-Identifier: GPL-3.0-or-later
//! What the eBPF plugin counted for each process: the page cache, the directory cache, and calls that open and close
//! files. It publishes these in shared memory, for the processes of an interval of its own.

#[cfg_attr(any(windows, target_os = "macos"), path = "none.rs")]
mod reader;

pub use reader::{Ebpf, Seen};

/// Which numbers there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub page_cache: bool,
    pub directory_cache: bool,
    pub calls: bool,
    pub failed_calls: bool,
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
