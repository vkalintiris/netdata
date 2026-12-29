// SPDX-License-Identifier: GPL-3.0-or-later
//! Which plugin connection defined each local chart last: only its end makes the chart obsolete, as in C.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use nd_model::Chart;
use rustc_hash::FxHashMap;

#[derive(Default)]
struct Table {
    connections: u64,
    /// By the address of the chart, which the weak reference keeps from being used again.
    charts: FxHashMap<usize, (Weak<Chart>, u64)>,
}

/// Shared by all plugin sessions of a daemon.
#[derive(Clone, Default)]
pub struct Definers(Arc<Mutex<Table>>);

impl Definers {
    fn table(&self) -> MutexGuard<'_, Table> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn connect(&self) -> u64 {
        let mut table = self.table();
        table.connections += 1;
        table.connections
    }

    pub(crate) fn defined(&self, chart: &Arc<Chart>, by: u64) {
        let key = Arc::as_ptr(chart) as usize;
        self.table().charts.insert(key, (Arc::downgrade(chart), by));
    }

    pub(crate) fn is_last(&self, chart: &Arc<Chart>, by: u64) -> bool {
        let key = Arc::as_ptr(chart) as usize;
        self.table().charts.get(&key).is_some_and(|c| c.1 == by)
    }

    /// The chart was removed, or its last definer is gone.
    pub(crate) fn forget(&self, chart: &Arc<Chart>) {
        self.table().charts.remove(&(Arc::as_ptr(chart) as usize));
    }
}
