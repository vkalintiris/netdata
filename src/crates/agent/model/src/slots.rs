// SPDX-License-Identifier: GPL-3.0-or-later
use std::{any::Any, sync::Arc};

use arc_swap::ArcSwapOption;

/// Who keeps data on hosts, charts and dimensions. Those with data on dimensions come first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum SlotId {
    Contexts,
    Ml,
    StreamSender,
    StreamReceiver,
    Replication,
    Health,
    Exporting,
    Metadata,
    Cloud,
    Functions,
    Plugins,
}

/// Slots of a host or a chart.
pub const ALL_SLOTS: usize = SlotId::Plugins as usize + 1;
/// Slots of a dimension. There are millions of them, so they have no room for subsystems that do not use it.
pub const DIMENSION_SLOTS: usize = SlotId::StreamSender as usize + 1;

type Entry = Box<dyn Any + Send + Sync>;

/// Data that subsystems above the model attach to an object. Each subsystem uses only its own [`SlotId`], with one type:
/// data of another type reads as none. The data must not hold its owner, or neither would ever be freed.
pub struct Slots<const N: usize = ALL_SLOTS>([ArcSwapOption<Entry>; N]);

impl<const N: usize> Default for Slots<N> {
    fn default() -> Self {
        Self(std::array::from_fn(|_| ArcSwapOption::empty()))
    }
}

fn typed<T: Send + Sync + 'static>(entry: &Entry) -> Option<&Arc<T>> {
    let typed = entry.downcast_ref();
    debug_assert!(typed.is_some(), "a slot holds one type");
    typed
}

impl<const N: usize> Slots<N> {
    /// None for a subsystem that has no room on dimensions.
    fn slot(&self, id: SlotId) -> Option<&ArcSwapOption<Entry>> {
        let slot = self.0.get(id as usize);
        debug_assert!(slot.is_some(), "{id:?} has no room here");
        slot
    }
    pub fn set<T: Send + Sync + 'static>(&self, id: SlotId, value: Arc<T>) {
        if let Some(slot) = self.slot(id) {
            slot.store(Some(Arc::new(Box::new(value))));
        }
    }
    pub fn clear(&self, id: SlotId) {
        if let Some(slot) = self.slot(id) {
            slot.store(None);
        }
    }
    pub fn get<T: Send + Sync + 'static>(&self, id: SlotId) -> Option<Arc<T>> {
        self.slot(id)?
            .load()
            .as_ref()
            .and_then(|entry| typed::<T>(entry).cloned())
    }
    /// All callers get the same data. `make` may run more than once when they come together.
    pub fn get_or_init<T: Send + Sync + 'static>(
        &self,
        id: SlotId,
        make: impl FnOnce() -> Arc<T>,
    ) -> Arc<T> {
        if let Some(known) = self.get(id) {
            return known;
        }
        let made = make();
        let Some(slot) = self.slot(id) else {
            return made;
        };
        let entry: Arc<Entry> = Arc::new(Box::new(made.clone()));
        let nothing: Option<Arc<Entry>> = None;
        let before = slot.compare_and_swap(&nothing, Some(entry));
        before
            .as_ref()
            .and_then(|known| typed::<T>(known).cloned())
            .unwrap_or(made)
    }
    /// Reads without sharing: cheaper than [`get`](Self::get) for each sample.
    pub fn with<T: Send + Sync + 'static, R>(
        &self,
        id: SlotId,
        read: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        self.slot(id)?
            .load()
            .as_ref()
            .and_then(|entry| typed(entry).map(|data| read(data)))
    }
}

impl<const N: usize> std::fmt::Debug for Slots<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Slots")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn those_who_come_together_share_one() {
        let slots: Slots = Slots::default();
        let start = std::sync::Barrier::new(8);
        let made: Vec<_> = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|i| {
                    let (slots, start) = (&slots, &start);
                    scope.spawn(move || {
                        start.wait();
                        slots.get_or_init(SlotId::Cloud, || Arc::new(i))
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(made.iter().all(|one| Arc::ptr_eq(one, &made[0])));
        assert_eq!(slots.with(SlotId::Cloud, |i: &i32| *i), Some(*made[0]));
    }
}
