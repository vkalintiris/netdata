// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc, Weak,
    atomic::{AtomicI64, AtomicU32},
};

use arc_swap::{ArcSwap, ArcSwapOption, Guard};
use indexmap::IndexMap;
use nd_base::DbMode;
use nd_storage::Tier;
use nd_system_info::SystemInfo;
use parking_lot::RwLock;
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use crate::{
    Chart, Connection, Hosts, Labels, Slots, Text, Variables, flags::atomic_flags, lifetime::Pins,
};

bitflags::bitflags! {
    /// The numbers are those of the C daemon, for logs and support tools. State of the stream sender, health and other
    /// subsystems is not here: they keep it in their slots.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct HostFlags: u32 {
        const VIRTUAL = 1 << 4;
        const COLLECTOR_ONLINE = 1 << 7;
        const ORPHAN = 1 << 8;
        const ARCHIVED = 1 << 9;
        const PENDING_OBSOLETE_CHARTS = 1 << 10;
        const PENDING_OBSOLETE_DIMENSIONS = 1 << 11;
        const EXPORTING_SEND = 1 << 19;
        const EXPORTING_DONT_SEND = 1 << 20;
        const METADATA_UPDATE = 1 << 23;
        const METADATA_LABELS = 1 << 24;
        const METADATA_INFO = 1 << 25;
        const PENDING_CONTEXT_LOAD = 1 << 26;
        const METADATA_CLAIM_ID = 1 << 27;
        const GLOBAL_FUNCTIONS_UPDATED = 1 << 28;
        const CONTEXTS_NEED_RETENTION = 1 << 29;
        /// All its charts are being made obsolete: a child that connects must try again later.
        const OBSOLETE_ALL_IN_PROGRESS = 1 << 30;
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
    pub mode: DbMode,
    /// How many samples a memory engine keeps for each dimension.
    pub history: u32,
    /// Highest resolution first. Tier 0 follows [`mode`](Self::mode); the others are always on disk.
    pub tiers: Box<[HostTier]>,
    pub variables: Variables,
    pub connection: Connection,
    /// Seconds of the wall clock, also for archived hosts; zero when unknown.
    pub last_connected: AtomicI64,
    pub last_disconnected: AtomicI64,
    pub node_id: ArcSwapOption<Uuid>,
    pub slots: Slots,
    pub(crate) info: ArcSwap<HostInfo>,
    pub(crate) labels: ArcSwap<Labels>,
    pub(crate) pins: Pins,
    pub(crate) charts: RwLock<Charts>,
    pub(crate) flags: AtomicU32,
}

atomic_flags!(Host, HostFlags);

impl Host {
    pub fn info(&self) -> Guard<Arc<HostInfo>> {
        self.info.load()
    }
    pub fn labels(&self) -> Guard<Arc<Labels>> {
        self.labels.load()
    }
    /// Collectors publish a number for the whole host. Parents learn of it at once.
    pub fn set_variable(&self, name: &str, value: f64) {
        if self.variables.set(name, value)
            && let Some(hosts) = self.hosts.upgrade()
        {
            hosts.hooks.host_variable_changed(self, name, value);
        }
    }

    /// A copy of the list, so that callers hold no lock while they work.
    pub fn charts(&self) -> Vec<Arc<Chart>> {
        self.charts.read().by_id.values().cloned().collect()
    }
    /// By id only, obsolete charts included.
    pub fn chart_by_id(&self, id: &str) -> Option<Arc<Chart>> {
        self.charts.read().by_id.get(id).cloned()
    }
    /// By name only, obsolete charts included.
    pub fn chart_by_name(&self, name: &str) -> Option<Arc<Chart>> {
        self.charts.read().by_name.get(name).cloned()
    }
}
