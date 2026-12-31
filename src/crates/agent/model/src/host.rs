// SPDX-License-Identifier: GPL-3.0-or-later
//! A host, which is this machine, a child or a virtual node: its description and labels, the storage of its tiers and its
//! charts.

mod labels;
pub(crate) mod life;
mod status;
#[cfg(test)]
mod tests;

pub use labels::{HostLabels, expand_variables};
pub use status::{HostData, HostStatus, IngestStatus, IngestType, Replicating};

use std::sync::{
    Arc, Weak,
    atomic::{AtomicI64, AtomicU32, Ordering},
};

use arc_swap::{ArcSwap, ArcSwapOption, Guard};
use indexmap::IndexMap;
use nd_base::{DbMode, Seconds};
use nd_storage::Tier;
use nd_system_info::SystemInfo;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use crate::{
    Chart, Connection, Hooks, Hosts, Labels, Slots, Text, Variables, flags::atomic_flags,
    host::life::Presence, lifetime::Pins, points::Shared,
};

bitflags::bitflags! {
    /// The numbers are those of the C daemon, for logs and support tools. State of the stream sender, health and other
    /// subsystems is not here: they keep it in their slots.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HostFlags: u32 {
        /// A plugin collects it. The flags up to `ARCHIVED` change only in `host/life.rs`.
        const VIRTUAL = 1 << 4;
        /// A child or a plugin sends its samples, or it is this host.
        const COLLECTOR_ONLINE = 1 << 7;
        /// Nobody has sent samples since it was made, or since its connection ended.
        const ORPHAN = 1 << 8;
        /// It has no charts in memory.
        const ARCHIVED = 1 << 9;
        /// Some charts are obsolete, or some dimensions with the next one. Cleared by the cleanup.
        const PENDING_OBSOLETE_CHARTS = 1 << 10;
        const PENDING_OBSOLETE_DIMENSIONS = 1 << 11;
        /// Rows of the host or its charts have to be stored; the next two say which of its own. Cleared when they are read.
        const METADATA_UPDATE = 1 << 23;
        const METADATA_LABELS = 1 << 24;
        const METADATA_INFO = 1 << 25;
        /// It comes from the database, and what it has is not known yet. Cleared by contexts.
        const PENDING_CONTEXT_LOAD = 1 << 26;
        /// It leaves the index, and nobody can pin it any more. Set before subsystems hear of the removal, never cleared.
        /// C has no number for it.
        const REMOVED = 1 << 31;
    }
}

/// Who a host says it is. A child may change it when it connects again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostInfo {
    pub hostname: Text,
    pub registry_hostname: Text,
    pub os: Text,
    pub timezone: Text,
    pub abbreviated_timezone: Text,
    pub utc_offset: i32,
    pub program_name: Text,
    pub program_version: Text,
    pub update_every: u32,
    pub ephemeral: bool,
    pub system: Arc<SystemInfo>,
}

type ChartIndex = IndexMap<Text, Arc<Chart>, FxBuildHasher>;

/// Both indexes change together.
#[derive(Default)]
pub(crate) struct Charts {
    pub by_id: ChartIndex,
    pub by_name: ChartIndex,
    /// The host is archived, or its collection ended: nobody can add a chart.
    pub closed: bool,
}

/// Where a host keeps its samples at one resolution.
#[derive(Clone)]
pub struct HostTier {
    pub engine: Arc<dyn Tier>,
    /// How many points of tier 0 make one of this tier.
    pub grouping: u32,
}

pub struct Host {
    pub machine_guid: Uuid,
    /// The machine GUID as the host wrote it: it is an identity in protocols and databases.
    pub machine_guid_text: Text,
    pub hosts: Weak<Hosts>,
    pub(crate) shared: Arc<Shared>,
    /// The host this daemon runs on.
    pub is_localhost: bool,
    pub mode: DbMode,
    /// How many samples a memory engine keeps for each dimension.
    pub history: u32,
    /// Highest resolution first. Tier 0 follows [`mode`](Self::mode); the others are always on disk.
    pub tiers: Box<[HostTier]>,
    pub variables: Variables,
    pub connection: Connection,
    /// Seconds of the wall clock, also for archived hosts; zero when unknown.
    pub last_connected: AtomicI64,
    /// Zero while it is connected.
    pub last_disconnected: AtomicI64,
    /// How often a child connected since the daemon started.
    pub connections: AtomicU32,
    /// See [`Host::shortest_interval`]; `u32::MAX` when no chart showed its interval.
    pub(crate) shortest_interval: AtomicU32,
    pub node_id: ArcSwapOption<Uuid>,
    pub slots: Slots,
    pub(crate) info: ArcSwap<HostInfo>,
    pub(crate) labels: ArcSwap<Labels>,
    pub(crate) pins: Pins,
    pub(crate) presence: Mutex<Presence>,
    pub(crate) charts: RwLock<Charts>,
    pub(crate) flags: AtomicU32,
}

atomic_flags!(Host, HostFlags);

impl Host {
    /// To tell the engines what no method of the model tells them.
    pub fn hooks(&self) -> &dyn Hooks {
        &*self.shared.hooks
    }
    pub fn info(&self) -> Guard<Arc<HostInfo>> {
        self.info.load()
    }
    pub fn labels(&self) -> Guard<Arc<Labels>> {
        self.labels.load()
    }
    /// Collectors publish a number for the whole host. Parents learn of it at once.
    pub fn set_variable(&self, name: &str, value: f64) {
        if self.variables.set(name, value) {
            self.hooks().host_variable_changed(self, name, value);
        }
    }

    /// A copy of the list, so that callers hold no lock while they work.
    pub fn charts(&self) -> Vec<Arc<Chart>> {
        self.charts.read().by_id.values().cloned().collect()
    }
    /// By id only, obsolete charts included. An id that is too long finds the chart that was defined with it.
    pub fn chart_by_id(&self, id: &str) -> Option<Arc<Chart>> {
        let id = crate::chart::cut_id(id);
        self.charts.read().by_id.get(id).cloned()
    }
    /// For viewers: by id, or else by name. Obsolete charts are not found, except while they replicate. It counts as an
    /// access, which keeps the cleanup away for a while.
    pub fn find_chart(&self, id_or_name: &str, now: Seconds) -> Option<Arc<Chart>> {
        let chart = {
            let charts = self.charts.read();
            let is_there = |chart: &&Arc<Chart>| chart.is_discoverable();
            let by_id = charts.by_id.get(id_or_name).filter(is_there);
            by_id
                .or_else(|| charts.by_name.get(id_or_name).filter(is_there))
                .cloned()
        }?;
        chart.touch_accessed(now);
        Some(chart)
    }

    /// The last step of removing a chart, with its collection locked.
    pub(crate) fn forget_chart(&self, chart: &Arc<Chart>) {
        let mut charts = self.charts.write();
        charts.by_id.shift_remove(&chart.id);
        charts.by_name.shift_remove(&chart.info().name);
    }

    /// Changes the labels in one step for readers. Returns whether anything changed; subsystems learn of it.
    /// `change` may run more than once when others change the labels too.
    pub fn change_labels(self: &Arc<Self>, change: impl Fn(&mut Labels)) -> bool {
        let changed = crate::chart::change_labels(&self.labels, change);
        if changed {
            self.described(HostFlags::METADATA_LABELS);
        }
        changed
    }
    /// Changes the description in one step for readers. Returns whether anything changed; subsystems learn of it.
    /// `change` may run more than once when others change it too.
    pub fn change_info(self: &Arc<Self>, change: impl Fn(&mut HostInfo)) -> bool {
        let changed = self.replace_info(change);
        if changed {
            self.described(HostFlags::METADATA_INFO);
        }
        changed
    }
    pub(crate) fn replace_info(&self, change: impl Fn(&mut HostInfo)) -> bool {
        let mut changed = false;
        self.info.rcu(|known| {
            let mut info = HostInfo::clone(known);
            change(&mut info);
            changed = info != **known;
            if changed {
                Arc::new(info)
            } else {
                known.clone()
            }
        });
        changed
    }
    fn described(self: &Arc<Self>, what: HostFlags) {
        let before = self.set_flags(what | HostFlags::METADATA_UPDATE);
        // It can still be removed before the hook runs: see [`crate::Hooks`].
        if !before.contains(HostFlags::REMOVED) {
            self.hooks().host_changed(self);
        }
    }

    pub fn is_virtual(&self) -> bool {
        self.flags().contains(HostFlags::VIRTUAL)
    }
    /// It is collected now: by this daemon, by a plugin for a virtual node, or by a child.
    pub fn is_online(&self) -> bool {
        let flags = self.flags();
        self.is_localhost
            || flags.contains(HostFlags::VIRTUAL)
            || (flags.contains(HostFlags::COLLECTOR_ONLINE) && !flags.contains(HostFlags::ORPHAN))
    }
    /// The seconds between points of the chart that is collected most often, since the child connected. None until a chart is
    /// defined or collected. A receiver derives from it how long a child may be silent. It only gets shorter.
    pub fn shortest_interval(&self) -> Option<u32> {
        Some(self.shortest_interval.load(Ordering::Relaxed)).filter(|every| *every != u32::MAX)
    }
    pub fn last_connected(&self) -> Seconds {
        self.last_connected.load(Ordering::Relaxed)
    }
    pub fn last_disconnected(&self) -> Seconds {
        self.last_disconnected.load(Ordering::Relaxed)
    }
}
