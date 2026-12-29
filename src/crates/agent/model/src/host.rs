// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU32, Ordering},
};

use arc_swap::{ArcSwap, ArcSwapOption};
use indexmap::IndexMap;
use nd_base::DbMode;
use parking_lot::RwLock;
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use crate::{Chart, Hosts, Labels, Slots, Text};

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
        const PENDING_HEALTH_INITIALIZATION = 1 << 17;
        const EXPORTING_SEND = 1 << 19;
        const EXPORTING_DONT_SEND = 1 << 20;
        const METADATA_UPDATE = 1 << 23;
        const METADATA_LABELS = 1 << 24;
        const METADATA_INFO = 1 << 25;
        const PENDING_CONTEXT_LOAD = 1 << 26;
        const METADATA_CLAIM_ID = 1 << 27;
        const GLOBAL_FUNCTIONS_UPDATED = 1 << 28;
        const PENDING_LABEL_RECHECK = 1 << 31;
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
}

type ChartIndex = IndexMap<Text, Arc<Chart>, FxBuildHasher>;

/// Both indexes change together.
#[derive(Default)]
pub(crate) struct Charts {
    pub by_id: ChartIndex,
    pub by_name: ChartIndex,
}

pub struct Host {
    pub machine_guid: Uuid,
    /// The machine GUID as the host wrote it: it is an identity in protocols and databases.
    pub machine_guid_text: Text,
    pub hosts: Weak<Hosts>,
    pub mode: DbMode,
    pub history: u32,
    pub info: ArcSwap<HostInfo>,
    pub labels: ArcSwap<Labels>,
    pub node_id: ArcSwapOption<Uuid>,
    pub slots: Slots,
    pub(crate) charts: RwLock<Charts>,
    pub(crate) flags: AtomicU32,
}

impl Host {
    pub fn flags(&self) -> HostFlags {
        HostFlags::from_bits_retain(self.flags.load(Ordering::Acquire))
    }
    /// Returns the flags before the change.
    pub fn set_flags(&self, flags: HostFlags) -> HostFlags {
        HostFlags::from_bits_retain(self.flags.fetch_or(flags.bits(), Ordering::AcqRel))
    }
    /// Returns the flags before the change.
    pub fn clear_flags(&self, flags: HostFlags) -> HostFlags {
        HostFlags::from_bits_retain(self.flags.fetch_and(!flags.bits(), Ordering::AcqRel))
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
