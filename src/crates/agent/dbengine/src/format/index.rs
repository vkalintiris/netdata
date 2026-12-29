// SPDX-License-Identifier: GPL-3.0-or-later
//! The pages of one datafile, grouped for its journal v2 (C: `pgc_open_cache_to_journal_v2`).

use std::collections::{BTreeMap, HashMap};

use nd_base::Seconds;

use super::journal_v2::{ExtentEntry, Index, IndexedPage};
use crate::Uuid;

/// One page to index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexPage {
    pub uuid: Uuid,
    pub start_time_s: Seconds,
    pub end_time_s: Seconds,
    pub update_every_s: u32,
    pub extent_offset: u64,
    /// Without padding.
    pub extent_size: u32,
}

/// Collects pages. The journal keeps one page per metric and start time: the one with the later end, then the
/// one in the earlier extent. Extents left without pages are dropped.
#[derive(Debug, Default)]
pub struct IndexBuilder {
    /// In the order the extents were first used, which is the order of the extent list.
    extents: Vec<ExtentEntry>,
    pages_of_extent: Vec<usize>,
    extent_at: HashMap<u64, usize>,
    metrics: BTreeMap<Uuid, BTreeMap<Seconds, IndexedPage>>,
}

impl IndexBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, page: IndexPage) {
        let pages = self.metrics.entry(page.uuid).or_default();
        let incumbent = pages.get(&page.start_time_s).copied();
        if let Some(old) = incumbent {
            let old_offset = self.extents[old.extent_index as usize].datafile_offset;
            let wins = if page.end_time_s != old.end_time_s {
                page.end_time_s > old.end_time_s
            } else {
                page.extent_offset < old_offset
            };
            if !wins {
                return;
            }
            self.pages_of_extent[old.extent_index as usize] -= 1;
        }

        let index = *self.extent_at.entry(page.extent_offset).or_insert_with(|| {
            self.extents.push(ExtentEntry {
                datafile_offset: page.extent_offset,
                datafile_size: page.extent_size,
                file_index: 0,
                pages: 0,
            });
            self.pages_of_extent.push(0);
            self.extents.len() - 1
        });
        self.pages_of_extent[index] += 1;
        pages.insert(
            page.start_time_s,
            IndexedPage {
                start_time_s: page.start_time_s,
                end_time_s: page.end_time_s,
                update_every_s: page.update_every_s,
                extent_index: index as u32,
            },
        );
    }

    /// `None` when there is nothing to index: then no journal v2 is written.
    pub fn finish(mut self) -> Option<Index> {
        if self.metrics.is_empty() {
            return None;
        }
        for (extent, &pages) in self.extents.iter_mut().zip(&self.pages_of_extent) {
            extent.pages = pages as u8;
        }

        // dropping emptied extents renumbers the rest in the order of the datafile, as C does
        if self.pages_of_extent.contains(&0) {
            let mut order: Vec<usize> = (0..self.extents.len())
                .filter(|&i| self.pages_of_extent[i] != 0)
                .collect();
            order.sort_by_key(|&i| self.extents[i].datafile_offset);
            let mut renumbered = vec![0u32; self.extents.len()];
            for (new, &old) in order.iter().enumerate() {
                renumbered[old] = new as u32;
            }
            self.extents = order.iter().map(|&i| self.extents[i]).collect();
            for page in self.metrics.values_mut().flat_map(BTreeMap::values_mut) {
                page.extent_index = renumbered[page.extent_index as usize];
            }
        }

        Some(Index {
            extents: self.extents,
            metrics: self
                .metrics
                .into_iter()
                .map(|(uuid, pages)| (uuid, pages.into_values().collect()))
                .collect(),
        })
    }
}
