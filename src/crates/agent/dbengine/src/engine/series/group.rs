// SPDX-License-Identifier: GPL-3.0-or-later
//! Readers that help each other.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use nd_base::Seconds;

use super::super::cache::{Key, Value};
use super::super::error::ReadError;
use super::super::file::{PageRef, Place};
use super::super::live::{MetricRef, PageData};
use super::super::sync::lock;
use crate::Uuid;

/// Memory for pages that were taken for others. Past it they are read again.
const MAX_HELD_BYTES: usize = 16 << 20;

/// Series that are read side by side.
///
/// An extent has pages of up to 109 metrics. The reader that loads one takes the pages out of it that the others of its group
/// need next, so that it is read and uncompressed once. A clone is the same group.
#[derive(Clone, Default)]
pub struct ReadGroup(Arc<Mutex<Members>>);

/// The number of a tier, and a metric.
type Metric = (usize, Uuid);

#[derive(Default)]
struct Members {
    last_id: u64,
    wanted: HashMap<Metric, Vec<Want>>,
    held: HashMap<Metric, Vec<(Key, PageData)>>,
    held_bytes: usize,
}

/// The seconds that a reader needs next.
struct Want {
    member: u64,
    first: Seconds,
    last: Seconds,
}

impl Members {
    fn take(&mut self, metric: &Metric, key: &Key) -> Option<PageData> {
        let held = self.held.get_mut(metric)?;
        let at = held.iter().position(|(held, _)| held == key)?;
        let (_, data) = held.swap_remove(at);
        self.held_bytes -= data.page.memory_len();
        Some(data)
    }

    fn hold(&mut self, metric: Metric, key: Key, data: PageData) {
        self.held_bytes += data.page.memory_len();
        self.held.entry(metric).or_default().push((key, data));
    }

    fn holds(&self, metric: &Metric, key: &Key) -> bool {
        self.held
            .get(metric)
            .is_some_and(|held| held.iter().any(|(held, _)| held == key))
    }

    /// Frees what nobody reads any more.
    fn forget(&mut self, metric: &Metric, member: u64) {
        let Some(wants) = self.wanted.get_mut(metric) else {
            return;
        };
        wants.retain(|want| want.member != member);
        if wants.is_empty() {
            self.wanted.remove(metric);
            let held = self.held.remove(metric).unwrap_or_default();
            self.held_bytes -= held
                .iter()
                .map(|(_, data)| data.page.memory_len())
                .sum::<usize>();
        }
    }
}

impl ReadGroup {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn join(&self) -> Member {
        let mut group = lock(&self.0);
        group.last_id += 1;
        Member {
            group: self.clone(),
            id: group.last_id,
            wants: None,
        }
    }

    #[cfg(test)]
    pub(super) fn held_pages(&self) -> usize {
        lock(&self.0).held.values().map(Vec::len).sum()
    }
}

/// A reader in its group.
pub(super) struct Member {
    group: ReadGroup,
    id: u64,
    wants: Option<Metric>,
}

impl Member {
    /// Asks the others for the pages of a metric in these seconds, and for no others.
    pub(super) fn want(&mut self, wanted: Option<(&MetricRef, Seconds, Seconds)>) {
        let metric = wanted.map(|(metric, ..)| (metric.tier.number, metric.entry.uuid));
        let mut group = lock(&self.group.0);
        if let Some(old) = self.wants.filter(|_| self.wants != metric) {
            group.forget(&old, self.id);
        }
        self.wants = metric;
        let (Some(metric), Some((_, first, last))) = (metric, wanted) else {
            return;
        };
        let wants = group.wanted.entry(metric).or_default();
        wants.retain(|want| want.member != self.id);
        wants.push(Want {
            member: self.id,
            first,
            last,
        });
    }

    /// This member has read a tier up to `next`.
    pub(super) fn passed(&self, tier: usize, next: Seconds) {
        let Some(metric) = self.wants.filter(|metric| metric.0 == tier) else {
            return;
        };
        let mut group = lock(&self.group.0);
        let wants = group.wanted.get_mut(&metric).into_iter().flatten();
        for want in wants.filter(|want| want.member == self.id) {
            want.first = want.first.max(next);
        }
    }

    pub(super) fn load(&self, metric: &MetricRef, page: &PageRef) -> Result<PageData, ReadError> {
        let tier = &metric.tier;
        let cache = &tier.shared.cache;
        let Place::Disk { file, offset, size } = &page.place else {
            return tier.load(&metric.entry, page);
        };
        let id = (tier.number, metric.entry.uuid);
        let key = file.key(metric.entry.uuid, page.start);
        let held = lock(&self.group.0).take(&id, &key);
        if let Some(data) = held.or_else(|| cache.page(&key)) {
            return Ok(data);
        }
        let extent = tier.extent(file, *offset, *size)?;
        let of_extent = |uuid, start| {
            let known = tier.registry.update_every(uuid);
            tier.page_of_extent(&extent, uuid, start, known)
                .map_err(|e| e.at(file.fileno, Some(*offset)))
        };
        let data = of_extent(&metric.entry.uuid, page.start)?;
        cache.insert(key, Value::Page(data.clone()));

        let mut group = lock(&self.group.0);
        for descriptor in extent.descriptors() {
            if group.held_bytes >= MAX_HELD_BYTES {
                break;
            }
            let metric = (tier.number, descriptor.uuid);
            let start = (descriptor.start_time_ut / 1_000_000) as Seconds;
            let Some(wants) = group.wanted.get(&metric).filter(|_| metric != id) else {
                continue;
            };
            let key = file.key(descriptor.uuid, start);
            // one that cannot be used fails when its own reader comes to it
            if wants.iter().any(|want| start <= want.last)
                && !group.holds(&metric, &key)
                && let Ok(data) = of_extent(&descriptor.uuid, start)
                && group.wanted.get(&metric).is_some_and(|wants| {
                    let needs = |want: &Want| start <= want.last && data.end >= want.first;
                    wants.iter().any(needs)
                })
            {
                group.hold(metric, key, data);
            }
        }
        Ok(data)
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        self.want(None);
    }
}
