// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc, Weak,
    atomic::{AtomicI64, AtomicU32, Ordering},
};

use arc_swap::ArcSwap;
use indexmap::IndexMap;
use nd_base::{ChartType, DbMode, Microseconds, Seconds};
use nd_storage::MetricGroup;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxBuildHasher;
use uuid::Uuid;

use crate::{Dimension, DimensionCollection, Host, Labels, Slots, Text};

bitflags::bitflags! {
    /// The numbers are those of the C daemon, for logs and support tools.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ChartFlags: u32 {
        const OBSOLETE = 1 << 3;
        const EXPORTING_SEND = 1 << 4;
        const EXPORTING_IGNORE = 1 << 5;
        const UPSTREAM_SEND = 1 << 6;
        const UPSTREAM_IGNORE = 1 << 7;
        const STORE_FIRST = 1 << 8;
        const HETEROGENEOUS = 1 << 9;
        const HOMOGENEOUS_CHECK = 1 << 10;
        const HIDDEN = 1 << 11;
        const SYNC_CLOCK = 1 << 12;
        const OBSOLETE_DIMENSIONS = 1 << 13;
        const METADATA_UPDATE = 1 << 14;
        const ANOMALY_DETECTION = 1 << 15;
        const PENDING_HEALTH_INITIALIZATION = 1 << 18;
        const SENDER_REPLICATION_IN_PROGRESS = 1 << 19;
        const SENDER_REPLICATION_FINISHED = 1 << 20;
        const RECEIVER_REPLICATION_IN_PROGRESS = 1 << 21;
        const RECEIVER_REPLICATION_FINISHED = 1 << 22;
        const BACKFILLED_HIGH_TIERS = 1 << 23;
        const UPSTREAM_SEND_VARIABLES = 1 << 24;
        const COLLECTION_FINISHED = 1 << 25;
        const PENDING_LABEL_RECHECK = 1 << 27;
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
    pub host: Weak<Host>,
    pub mode: DbMode,
    pub info: ArcSwap<ChartInfo>,
    pub labels: ArcSwap<Labels>,
    /// In the order of creation: it is visible in protocols and answers.
    pub dimensions: RwLock<DimensionIndex>,
    pub collection: Mutex<ChartCollection>,
    pub slots: Slots,
    pub(crate) flags: AtomicU32,
    /// Changes when the definition must be sent to the parent again.
    pub(crate) version: AtomicU32,
    pub(crate) update_every: AtomicU32,
    pub(crate) last_accessed: AtomicI64,
}

/// Everything that collection changes. Its owner is whoever feeds the chart: a plugin, a collector or a child.
///
/// Take this lock before [`Chart::dimensions`], and never while holding it.
pub struct ChartCollection {
    pub dimensions: Vec<DimensionCollection>,
    pub groups: Vec<Arc<dyn MetricGroup>>,
    pub last_collected: Microseconds,
    pub last_updated: Microseconds,
    pub since_last_update: Microseconds,
    pub counter: u32,
    pub counter_done: u32,
    pub current_entry: u32,
    /// The size of the round robin of the memory modes; a small constant for dbengine.
    pub entries: u32,
    /// The clock stepped back while samples were ignored, so rates start again.
    pub restart_rates: bool,
    /// Spreads the writes of the higher tiers over time.
    pub modulo: u16,
}

impl Chart {
    pub fn flags(&self) -> ChartFlags {
        ChartFlags::from_bits_retain(self.flags.load(Ordering::Acquire))
    }
    /// Returns the flags before the change.
    pub fn set_flags(&self, flags: ChartFlags) -> ChartFlags {
        ChartFlags::from_bits_retain(self.flags.fetch_or(flags.bits(), Ordering::AcqRel))
    }
    /// Returns the flags before the change.
    pub fn clear_flags(&self, flags: ChartFlags) -> ChartFlags {
        ChartFlags::from_bits_retain(self.flags.fetch_and(!flags.bits(), Ordering::AcqRel))
    }
    pub fn version(&self) -> u32 {
        self.version.load(Ordering::Relaxed)
    }
    pub fn update_every(&self) -> u32 {
        self.update_every.load(Ordering::Relaxed)
    }
    pub fn last_accessed(&self) -> Seconds {
        self.last_accessed.load(Ordering::Relaxed)
    }

    pub fn is_replicating(&self) -> bool {
        let flags = self.flags();
        flags.intersects(
            ChartFlags::SENDER_REPLICATION_IN_PROGRESS
                | ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS,
        ) && !flags.intersects(
            ChartFlags::SENDER_REPLICATION_FINISHED | ChartFlags::RECEIVER_REPLICATION_FINISHED,
        )
    }
    pub fn is_available_for_viewers(&self) -> bool {
        !self
            .flags()
            .intersects(ChartFlags::HIDDEN | ChartFlags::OBSOLETE)
            && self.mode != DbMode::None
            && !self.dimensions.read().is_empty()
    }
    pub fn is_available_for_exporting_and_alerts(&self) -> bool {
        !self.flags().contains(ChartFlags::OBSOLETE) && !self.dimensions.read().is_empty()
    }
}
