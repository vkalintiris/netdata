// SPDX-License-Identifier: GPL-3.0-or-later
//! ZFS datasets without a quota have the size of their pool, and would repeat its charts and alerts.

use std::{collections::HashMap, time::Duration};

use nd_text::SimplePattern;

use crate::modules::linux::mountinfo::Mount;

const RECHECK: Duration = Duration::from_secs(300);

pub(super) struct Zfs {
    /// Otherwise the pattern decides.
    heuristic: bool,
    pattern: SimplePattern,
    /// A container sees mounts of its own.
    in_lxc: bool,
    /// By name: when its size was read, and the size.
    pools: HashMap<String, (Duration, u64)>,
    /// By source: when it was decided, and whether it is left out.
    datasets: HashMap<String, (Duration, bool)>,
}

impl Zfs {
    pub fn new(heuristic: bool, pattern: SimplePattern, in_lxc: bool) -> Self {
        Self {
            heuristic,
            pattern,
            in_lxc,
            pools: HashMap::new(),
            datasets: HashMap::new(),
        }
    }

    /// A dataset has a `/` in its source. The root is always charted.
    fn is_dataset(&self, m: &Mount) -> bool {
        m.filesystem == "zfs" && m.point != "/" && !self.in_lxc && m.source.contains('/')
    }

    /// Whether it is left out without asking the filesystem.
    pub fn known_excluded(&self, now: Duration, m: &Mount) -> bool {
        if !self.is_dataset(m) {
            return false;
        }
        if !self.heuristic {
            return self.pattern.matches(&m.point);
        }
        self.datasets
            .get(&m.source)
            .is_some_and(|(at, excluded)| *excluded && now.saturating_sub(*at) < RECHECK)
    }

    /// Takes what was read of `m`, and says whether it is left out.
    pub fn excluded(&mut self, now: Duration, m: &Mount, capacity: u64) -> bool {
        let is_pool = m.filesystem == "zfs" && !m.source.is_empty() && !m.source.contains('/');
        if self.heuristic && is_pool {
            let fresh = |(at, _): &(Duration, u64)| now.saturating_sub(*at) < RECHECK;
            if !self.pools.get(&m.source).is_some_and(fresh) {
                self.pools.insert(m.source.clone(), (now, capacity));
            }
        }
        if !self.is_dataset(m) {
            return false;
        }
        if !self.heuristic {
            return self.pattern.matches(&m.point);
        }
        let pool = m.source.split('/').next().unwrap_or_default();
        // a pool that was not seen for long may be gone
        let Some((_, size)) = self
            .pools
            .get(pool)
            .filter(|(at, size)| *size > 0 && now.saturating_sub(*at) < RECHECK * 2)
        else {
            return false;
        };
        let excluded = capacity >= *size;
        self.datasets.insert(m.source.clone(), (now, excluded));
        excluded
    }
}
