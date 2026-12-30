// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts and dimensions that a connection has named, found again by `SLOT:`, by position or by id.

use std::sync::Arc;

use nd_base::{Seconds, SnFlags};
use nd_model::collect::ReplicatedState;
use nd_model::{Chart, ChartFlags, Collected, Dimension, DimensionFlags, Host};
use nd_plugin_proto::command::Slot;
use rustc_hash::FxHashMap;

/// One point of a `BEGIN2` or a replication window, waiting for the end of its group.
#[derive(Clone, Copy)]
pub(crate) struct Point {
    pub collected: Collected,
    pub value: f64,
    pub flags: SnFlags,
}

pub(crate) struct DimState {
    pub dim: Arc<Dimension>,
    /// Of `SET`; waits for the `END` of the chart, over `BEGIN` lines too, as in C.
    pub set: Option<Collected>,
    pub point: Option<Point>,
    /// In a box because only replication has it, and every sample passes here.
    pub restore: Option<Box<ReplicatedState>>,
    /// The end of what was stored before the first request of a replication. An answer can begin before it, because other dimensions of the
    /// chart lack more; and what is stored already would count twice in the higher tiers.
    pub stored_until: Seconds,
}

impl DimState {
    fn new(dim: Arc<Dimension>) -> Self {
        Self {
            stored_until: stored_until(&dim),
            dim,
            set: None,
            point: None,
            restore: None,
        }
    }
}

fn stored_until(dim: &Dimension) -> Seconds {
    let stored = dim.metrics.first().and_then(|metric| metric.retention());
    stored.map_or(0, |has| has.last)
}

pub(crate) struct ChartState {
    pub chart: Arc<Chart>,
    pub dims: Vec<DimState>,
    by_id: FxHashMap<Box<[u8]>, u32>,
    /// By `SLOT:` of the dimension: its index in `dims` plus one.
    slots: Vec<u32>,
    /// The last `DIMENSION` had a slot, so the values come with slots too.
    pub uses_slots: bool,
    /// Peers send values in the order of the definitions.
    cursor: usize,
    /// Replication answers in a row that asked for data we have.
    pub stuck: u8,
}

fn lossy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

impl ChartState {
    fn new(chart: Arc<Chart>) -> Self {
        Self {
            chart,
            dims: Vec::new(),
            by_id: FxHashMap::default(),
            slots: Vec::new(),
            uses_slots: false,
            cursor: 0,
            stuck: 0,
        }
    }

    /// A replication begins, maybe after live samples of this connection.
    pub fn note_stored(&mut self) {
        for state in &mut self.dims {
            state.stored_until = stored_until(&state.dim);
        }
    }

    fn is_removed(dim: &Dimension) -> bool {
        dim.flags().contains(DimensionFlags::REMOVED)
    }

    /// Keeps `dim` under its id, in the place of one that was removed. One entry for each dimension, however many ways a
    /// peer may write its id.
    pub fn remember(&mut self, dim: Arc<Dimension>) -> usize {
        let id = dim.id.as_bytes().to_vec();
        let id = id.as_slice();
        if let Some(&at) = self.by_id.get(id) {
            if let Some(state) = self.dims.get_mut(at as usize) {
                if !Arc::ptr_eq(&state.dim, &dim) {
                    *state = DimState::new(dim);
                }
                return at as usize;
            }
        }
        let at = self.dims.len();
        self.dims.push(DimState::new(dim));
        self.by_id.insert(id.into(), at as u32);
        at
    }

    /// The `SLOT:` of a `DIMENSION` line.
    pub fn put_slot(&mut self, slot: Slot, at: usize) {
        self.uses_slots = slot.is_some();
        let Some(slot) = slot else {
            return;
        };
        let slot = slot.get() as usize;
        if self.slots.len() < slot {
            self.slots.resize(slot, 0);
        }
        if let Some(entry) = self.slots.get_mut(slot - 1) {
            *entry = at as u32 + 1;
        }
    }

    fn find(&mut self, id: &[u8]) -> Option<usize> {
        let text = lossy(id);
        let known = self.by_id.get(text.as_bytes()).map(|&at| at as usize);
        if let Some(at) = known
            && self.dims.get(at).is_some_and(|d| !Self::is_removed(&d.dim))
        {
            return Some(at);
        }
        let dim = self.chart.dimension(&text)?;
        Some(self.remember(dim))
    }

    /// The dimension a value is for. None breaks the protocol.
    pub fn dimension(&mut self, slot: Slot, id: &[u8]) -> Option<usize> {
        if id.is_empty() {
            return None;
        }
        if self.uses_slots {
            // a slot that was filled is trusted
            let slot = slot?.get() as usize;
            let entry = *self.slots.get(slot - 1)?;
            if let Some(at) = (entry as usize).checked_sub(1)
                && self.dims.get(at).is_some_and(|d| !Self::is_removed(&d.dim))
            {
                return Some(at);
            }
            let at = self.find(id)?;
            if let Some(entry) = self.slots.get_mut(slot - 1) {
                *entry = at as u32 + 1;
            }
            return Some(at);
        }
        let next = if self.cursor < self.dims.len() {
            self.cursor
        } else {
            0
        };
        let at = match self.dims.get(next) {
            Some(d) if d.dim.id.as_bytes() == id && !Self::is_removed(&d.dim) => next,
            _ => self.find(id)?,
        };
        self.cursor = at + 1;
        Some(at)
    }
}

/// Drops the entries that are `gone`, and keeps the indexes by id and by slot right.
fn compact<T>(
    items: &mut Vec<T>,
    by_id: &mut FxHashMap<Box<[u8]>, u32>,
    slots: &mut [u32],
    gone: impl Fn(&T) -> bool,
) {
    if !items.iter().any(&gone) {
        return;
    }
    let mut moved = Vec::with_capacity(items.len());
    let mut kept = 0u32;
    items.retain(|item| {
        let stays = !gone(item);
        moved.push(stays.then_some(kept));
        kept += u32::from(stays);
        stays
    });
    let now_at = |at: u32| moved.get(at as usize).copied().flatten();
    by_id.retain(|_, at| now_at(*at).map(|new| *at = new).is_some());
    for entry in slots {
        *entry = entry.checked_sub(1).and_then(now_at).map_or(0, |at| at + 1);
    }
    items.shrink_to_fit();
    by_id.shrink_to_fit();
}

/// The charts of one host.
#[derive(Default)]
pub(crate) struct HostCache {
    charts: Vec<ChartState>,
    by_id: FxHashMap<Box<[u8]>, u32>,
    /// By `SLOT:` of the chart: its index in `charts` plus one.
    slots: Vec<u32>,
}

impl HostCache {
    pub fn get_mut(&mut self, at: usize) -> Option<&mut ChartState> {
        self.charts.get_mut(at)
    }

    pub fn iter(&self) -> impl Iterator<Item = &ChartState> {
        self.charts.iter()
    }

    /// Frees the charts and dimensions that were removed. `forget` hears of the charts.
    pub fn sweep(&mut self, mut forget: impl FnMut(&Arc<Chart>)) {
        let removed = |c: &ChartState| c.chart.flags().contains(ChartFlags::REMOVED);
        for state in &mut self.charts {
            if removed(state) {
                forget(&state.chart);
                continue;
            }
            let gone = |d: &DimState| ChartState::is_removed(&d.dim);
            if state.dims.iter().any(gone) {
                compact(&mut state.dims, &mut state.by_id, &mut state.slots, gone);
                state.cursor = 0;
            }
        }
        compact(&mut self.charts, &mut self.by_id, &mut self.slots, removed);
    }

    /// One entry for each chart, under its own id.
    pub fn remember(&mut self, chart: Arc<Chart>) -> usize {
        let id = chart.id.as_bytes().to_vec();
        let id = id.as_slice();
        if let Some(&at) = self.by_id.get(id) {
            if let Some(state) = self.charts.get_mut(at as usize) {
                if !Arc::ptr_eq(&state.chart, &chart) {
                    *state = ChartState::new(chart);
                }
                return at as usize;
            }
        }
        let at = self.charts.len();
        self.charts.push(ChartState::new(chart));
        self.by_id.insert(id.into(), at as u32);
        at
    }

    pub fn put_slot(&mut self, slot: Slot, at: usize) {
        let Some(slot) = slot else {
            return;
        };
        let slot = slot.get() as usize;
        if self.slots.len() < slot {
            self.slots.resize(slot, 0);
        }
        if let Some(entry) = self.slots.get_mut(slot - 1) {
            *entry = at as u32 + 1;
        }
    }

    /// The chart of a `BEGIN`: by its slot when that one is filled, else by id.
    pub fn chart(&mut self, host: &Host, slot: Slot, id: Option<&[u8]>) -> Option<usize> {
        if let Some(slot) = slot
            && let Some(at) = self
                .slots
                .get(slot.get() as usize - 1)
                .and_then(|&entry| (entry as usize).checked_sub(1))
            && self
                .charts
                .get(at)
                .is_some_and(|c| !c.chart.flags().contains(ChartFlags::REMOVED))
        {
            return Some(at);
        }
        let text = lossy(id.filter(|id| !id.is_empty())?);
        let known = self
            .by_id
            .get(text.as_bytes())
            .map(|&at| at as usize)
            .filter(|&at| {
                self.charts
                    .get(at)
                    .is_some_and(|c| !c.chart.flags().contains(ChartFlags::REMOVED))
            });
        let at = match known {
            Some(at) => at,
            None => {
                let chart = host.chart_by_id(&text)?;
                self.remember(chart)
            }
        };
        let obsolete = self
            .charts
            .get(at)
            .is_some_and(|c| c.chart.flags().contains(ChartFlags::OBSOLETE));
        if !obsolete {
            self.put_slot(slot, at);
        }
        Some(at)
    }
}
