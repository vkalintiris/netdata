// SPDX-License-Identifier: GPL-3.0-or-later
pub(crate) mod collectors;
mod define;
mod name;
mod retention;
mod retire;
#[cfg(test)]
mod tests;

pub use define::{ChartSpec, DefineError, DimensionSpec};
pub(crate) use name::cut as cut_id;
pub(crate) use retire::{Told, change_labels};

use std::sync::{
    Arc, Weak,
    atomic::{AtomicI64, AtomicU32, Ordering},
};

use arc_swap::{ArcSwap, Guard};
use indexmap::IndexMap;
use nd_base::{ChartType, DbMode, Microseconds, Seconds};
use nd_storage::MetricGroup;
use parking_lot::{ArcMutexGuard, Mutex, MutexGuard, RawMutex, RwLock};
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use crate::{
    Dimension, DimensionCollection, Host, Labels, Slots, Text, Variables, flags::atomic_flags,
    points::Shared,
};

bitflags::bitflags! {
    /// The numbers are those of the C daemon, for logs and support tools.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ChartFlags: u32 {
        /// Nobody collects it. Set by its collector or the cleanup, cleared by the next sample or definition.
        const OBSOLETE = 1 << 3;
        /// The first value is stored too, also that of a counter. As its definition says.
        const STORE_FIRST = 1 << 8;
        /// As its definition says.
        const HIDDEN = 1 << 11;
        /// The next update takes its time from the clock, not from the collector, and clears it. Set by definitions.
        const SYNC_CLOCK = 1 << 12;
        /// At least one dimension is obsolete. Cleared by the cleanup.
        const OBSOLETE_DIMENSIONS = 1 << 13;
        /// Its rows have to be stored. Set by definitions and changes, cleared when the rows are read.
        const METADATA_UPDATE = 1 << 14;
        /// Made by machine learning: it goes to a parent only if an option says so. Set by `nd-pulse`, never cleared.
        const ANOMALY_DETECTION = 1 << 15;
        /// Its alerts have to be made. Set by definitions and by health, which clears it.
        const PENDING_HEALTH_INITIALIZATION = 1 << 18;
        /// The parent gets the history. Set and cleared by the sender.
        const SENDER_REPLICATION_IN_PROGRESS = 1 << 19;
        /// The child sends the history. Set by `nd-ingest`, cleared by the last answer or the end of the connection.
        const RECEIVER_REPLICATION_IN_PROGRESS = 1 << 21;
        /// The higher tiers were asked for, once. Never cleared.
        const BACKFILLED_HIGH_TIERS = 1 << 23;
        /// Set by a changed variable, cleared by the sender.
        const UPSTREAM_SEND_VARIABLES = 1 << 24;
        /// Its collection ended for good. Never cleared.
        const COLLECTION_FINISHED = 1 << 25;
        /// Alerts may select it differently now. Set by changes, cleared by health.
        const PENDING_LABEL_RECHECK = 1 << 27;
        /// It is in no index any more, and nobody may collect into it. Set under the collection lock, never cleared.
        const REMOVED = 1 << 28;
    }
}

/// What a chart is, as opposed to what it measures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartInfo {
    /// `type.name`, unique in the host.
    pub name: Text,
    pub family: Text,
    pub title: Text,
    pub units: Text,
    pub context: Text,
    pub plugin: Text,
    pub module: Text,
    pub priority: i32,
    pub chart_type: ChartType,
}

type DimensionIndex = IndexMap<Text, Arc<Dimension>, FxBuildHasher>;

pub struct Chart {
    pub uuid: Uuid,
    /// `type.id`, unique in the host.
    pub id: Text,
    /// The part of the id before the first dot, as the collector gave it.
    pub type_id: Text,
    /// The name as the collector gave it, without the type; empty when it gave none. The database keeps it.
    pub name_part: Text,
    pub host: Weak<Host>,
    pub mode: DbMode,
    pub variables: Variables,
    pub slots: Slots,
    /// The [`version`](Self::version) that the parent knows; zero when it knows none.
    pub sent_version: AtomicU32,
    pub(crate) info: ArcSwap<ChartInfo>,
    pub(crate) labels: ArcSwap<Labels>,
    /// In the order of creation: it is visible in protocols and answers.
    pub(crate) dimensions: RwLock<DimensionIndex>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) collection: Arc<Mutex<ChartCollection>>,
    pub(crate) flags: AtomicU32,
    /// Changes when the definition must be sent to the parent again.
    pub(crate) version: AtomicU32,
    pub(crate) update_every: AtomicU32,
    pub(crate) last_accessed: AtomicI64,
    pub(crate) last_arrival: AtomicI64,
    /// The second of [`ChartCollection::last_updated`], for those who do not collect.
    pub(crate) last_updated: AtomicI64,
}

/// The collection lock without a borrow, for an update that is open. It stays on its thread.
pub type OwnedCollectionGuard = ArcMutexGuard<RawMutex, ChartCollection>;

/// Everything that collection changes. Its owner is whoever feeds the chart: a plugin, a collector or a child.
pub struct ChartCollection {
    /// In the order of creation, as in the index. A dimension knows its place here.
    pub(crate) dimensions: Vec<DimensionCollection>,
    pub groups: Vec<Arc<dyn MetricGroup>>,
    pub last_collected: Microseconds,
    pub last_updated: Microseconds,
    /// The latest that `last_updated` was: where the storage ends. A child that sends points again moves only the other one
    /// back.
    pub(crate) stored_until: Microseconds,
    pub since_last_update: Microseconds,
    pub counter: u32,
    pub counter_done: u32,
    pub current_entry: u32,
    /// The size of the round robin of the memory modes; a small constant for dbengine.
    pub entries: u32,
    /// The clock stepped back while samples were ignored, so rates start again.
    pub restart_rates: bool,
    /// After a clock that was set back: how many dimensions had a value since then. None once all have
    /// that are not obsolete.
    pub(crate) stored_since_restart: Option<usize>,
    /// Spreads the writes of the higher tiers over time.
    pub modulo: u16,
}

atomic_flags!(Chart, ChartFlags);

impl Chart {
    pub fn version(&self) -> u32 {
        self.version.load(Ordering::Relaxed)
    }
    pub fn update_every(&self) -> u32 {
        self.update_every.load(Ordering::Relaxed)
    }
    pub fn last_accessed(&self) -> Seconds {
        self.last_accessed.load(Ordering::Relaxed)
    }

    /// It follows the clock back too: otherwise a jump forward would keep the chart until that time comes.
    pub fn touch_accessed(&self, now: Seconds) {
        self.last_accessed.store(now, Ordering::Relaxed);
    }
    /// Collectors publish a number for alerts. Parents get it with the next samples.
    pub fn set_variable(&self, name: &str, value: f64) {
        if self.variables.set(name, value) {
            self.set_flags(ChartFlags::UPSTREAM_SEND_VARIABLES);
        }
    }
    /// When the last sample arrived, in seconds since boot; zero when none did since the start. Unlike the times of
    /// samples it does not depend on the clock of a child.
    pub fn last_arrival(&self) -> Seconds {
        self.last_arrival.load(Ordering::Relaxed)
    }
    /// It never goes back.
    pub fn touch_arrival(&self, since_boot: Seconds) {
        self.last_arrival.fetch_max(since_boot, Ordering::Relaxed);
    }
    pub fn last_updated(&self) -> Seconds {
        self.last_updated.load(Ordering::Relaxed)
    }

    pub fn info(&self) -> Guard<Arc<ChartInfo>> {
        self.info.load()
    }
    pub fn labels(&self) -> Guard<Arc<Labels>> {
        self.labels.load()
    }
    /// A copy of the list, so that callers hold no lock while they work.
    pub fn dimensions(&self) -> Vec<Arc<Dimension>> {
        self.dimensions.read().values().cloned().collect()
    }
    /// Obsolete dimensions included.
    pub fn dimension(&self, id: &str) -> Option<Arc<Dimension>> {
        self.dimensions.read().get(id).cloned()
    }

    /// Not reentrant: hooks that run under this lock get what they need as arguments.
    pub fn lock_collection(&self) -> MutexGuard<'_, ChartCollection> {
        self.collection.lock()
    }
    pub fn lock_collection_owned(&self) -> OwnedCollectionGuard {
        self.collection.lock_arc()
    }

    pub fn is_replicating(&self) -> bool {
        self.flags().intersects(
            ChartFlags::SENDER_REPLICATION_IN_PROGRESS
                | ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS,
        )
    }
    /// Viewers can find it by its id or name.
    pub fn is_discoverable(&self) -> bool {
        !self.flags().contains(ChartFlags::OBSOLETE) || self.is_replicating()
    }
    pub fn is_available_for_viewers(&self) -> bool {
        !self
            .flags()
            .intersects(ChartFlags::HIDDEN | ChartFlags::OBSOLETE)
            && self.mode != DbMode::None
            && !self.has_no_dimensions()
    }
    pub fn is_available_for_exporting_and_alerts(&self) -> bool {
        !self.flags().contains(ChartFlags::OBSOLETE) && !self.has_no_dimensions()
    }
    /// Callers may be reading the dimensions already.
    fn has_no_dimensions(&self) -> bool {
        self.dimensions.read_recursive().is_empty()
    }
}

impl ChartCollection {
    pub fn dimensions(&self) -> &[DimensionCollection] {
        &self.dimensions
    }
    /// The state of a dimension of this chart; None when the dimension was removed.
    pub fn dimension_mut(&mut self, dimension: &Dimension) -> Option<&mut DimensionCollection> {
        self.dimensions
            .get_mut(dimension.position.load(Ordering::Relaxed) as usize)
            .filter(|found| std::ptr::eq(&*found.dimension, dimension))
    }
    /// The only two ways to change the list, because dimensions know their places.
    pub(crate) fn push_dimension(&mut self, state: DimensionCollection) {
        // cannot fail: so many do not fit in memory
        let position = u32::try_from(self.dimensions.len()).unwrap_or(u32::MAX);
        state.dimension.position.store(position, Ordering::Relaxed);
        self.dimensions.push(state);
    }
    /// In one pass: those that stay move to their new places once.
    pub(crate) fn remove_dimensions(
        &mut self,
        goes: impl Fn(&DimensionCollection) -> bool,
    ) -> Vec<DimensionCollection> {
        let Some(first) = self.dimensions.iter().position(&goes) else {
            return Vec::new();
        };
        let mut removed = Vec::new();
        for state in self.dimensions.split_off(first) {
            if goes(&state) {
                state.dimension.position.store(u32::MAX, Ordering::Relaxed);
                removed.push(state);
            } else {
                self.push_dimension(state);
            }
        }
        removed
    }
}
