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
/// another type is a bug and panics. The data must not hold its owner, or neither would ever be freed.
pub struct Slots<const N: usize = ALL_SLOTS>([ArcSwapOption<Entry>; N]);

impl<const N: usize> Default for Slots<N> {
    fn default() -> Self {
        Self(std::array::from_fn(|_| ArcSwapOption::empty()))
    }
}

fn typed<T: Send + Sync + 'static>(entry: &Entry) -> &Arc<T> {
    entry.downcast_ref().expect("a slot holds one type")
}

impl<const N: usize> Slots<N> {
    pub fn set<T: Send + Sync + 'static>(&self, id: SlotId, value: Arc<T>) {
        self.0[id as usize].store(Some(Arc::new(Box::new(value))));
    }
    pub fn clear(&self, id: SlotId) {
        self.0[id as usize].store(None);
    }
    pub fn get<T: Send + Sync + 'static>(&self, id: SlotId) -> Option<Arc<T>> {
        self.0[id as usize]
            .load()
            .as_ref()
            .map(|entry| typed::<T>(entry).clone())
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
        let slot = &self.0[id as usize];
        let made = make();
        let entry: Arc<Entry> = Arc::new(Box::new(made.clone()));
        let nothing: Option<Arc<Entry>> = None;
        let before = slot.compare_and_swap(&nothing, Some(entry));
        before
            .as_ref()
            .map_or(made, |known| typed::<T>(known).clone())
    }
    /// Reads without sharing: cheaper than [`get`](Self::get) for each sample.
    pub fn with<T: Send + Sync + 'static, R>(
        &self,
        id: SlotId,
        read: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        self.0[id as usize]
            .load()
            .as_ref()
            .map(|entry| read(typed(entry)))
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
