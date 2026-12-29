// SPDX-License-Identifier: GPL-3.0-or-later
use std::{any::Any, sync::Arc};

use arc_swap::ArcSwapOption;

/// Who keeps data on hosts, charts and dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum SlotId {
    Contexts,
    Ml,
    Health,
    StreamSender,
    StreamReceiver,
    Replication,
    Exporting,
    Cloud,
    Functions,
}

type Entry = Box<dyn Any + Send + Sync>;

/// Data that subsystems above the model attach to an object. Each subsystem uses only its own [`SlotId`], with one type.
#[derive(Default)]
pub struct Slots([ArcSwapOption<Entry>; SlotId::Functions as usize + 1]);

impl Slots {
    pub fn set<T: Send + Sync + 'static>(&self, id: SlotId, value: Arc<T>) {
        self.0[id as usize].store(Some(Arc::new(Box::new(value))));
    }
    pub fn clear(&self, id: SlotId) {
        self.0[id as usize].store(None);
    }
    /// Panics when the slot holds another type: that is a bug, not a state.
    pub fn get<T: Send + Sync + 'static>(&self, id: SlotId) -> Option<Arc<T>> {
        let entry = self.0[id as usize].load();
        let value = entry.as_ref()?.downcast_ref::<Arc<T>>();
        Some(value.expect("a slot holds one type").clone())
    }
}

impl std::fmt::Debug for Slots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Slots")
    }
}
