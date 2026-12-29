// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU32, Ordering},
};

use arc_swap::ArcSwap;
use nd_base::{Algorithm, Microseconds, STORAGE_TIERS, Seconds, StoragePoint};
use nd_storage::{Collector, Metric};
use uuid::Uuid;

use crate::{Chart, Slots, Text};

bitflags::bitflags! {
    /// The numbers are those of the C daemon, for logs and support tools.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct DimensionFlags: u32 {
        const OBSOLETE = 1;
        const METADATA_UPDATE = 1 << 1;
        const META_HIDDEN = 1 << 2;
        const ML_MODEL_LOAD = 1 << 3;
    }
}

/// What a dimension is, as opposed to what it measures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DimensionInfo {
    pub name: Text,
    pub algorithm: Algorithm,
    pub multiplier: i32,
    /// Never zero.
    pub divisor: i32,
    pub hidden: bool,
    pub ignore_resets: bool,
    pub float: bool,
}

pub struct Dimension {
    pub uuid: Uuid,
    pub id: Text,
    pub chart: Weak<Chart>,
    pub info: ArcSwap<DimensionInfo>,
    /// One for each tier in use, shared with readers.
    pub metrics: Vec<Arc<dyn Metric>>,
    pub slots: Slots,
    pub(crate) flags: AtomicU32,
}

impl Dimension {
    pub fn flags(&self) -> DimensionFlags {
        DimensionFlags::from_bits_retain(self.flags.load(Ordering::Acquire))
    }
    /// Returns the flags before the change.
    pub fn set_flags(&self, flags: DimensionFlags) -> DimensionFlags {
        DimensionFlags::from_bits_retain(self.flags.fetch_or(flags.bits(), Ordering::AcqRel))
    }
    /// Returns the flags before the change.
    pub fn clear_flags(&self, flags: DimensionFlags) -> DimensionFlags {
        DimensionFlags::from_bits_retain(self.flags.fetch_and(!flags.bits(), Ordering::AcqRel))
    }
}

/// Collected values keep their type: integers above 2^53 do not fit in a double.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lane {
    /// `max` is a magnitude.
    Integer {
        collected: i64,
        last: i64,
        max: u64,
    },
    Float {
        collected: f64,
        last: f64,
        max: f64,
    },
}

/// The collection state of one dimension. It lives in [`crate::ChartCollection`], under the lock of the chart.
pub struct DimensionCollection {
    pub dimension: Arc<Dimension>,
    pub lane: Lane,
    pub updated: bool,
    /// The last accepted update of the chart lacked this dimension.
    pub previous_missing: bool,
    pub counter: u32,
    pub last_collected_time: Microseconds,
    pub calculated: f64,
    pub last_calculated: f64,
    pub last_stored: f64,
    pub tiers: Vec<TierCollection>,
    /// The version of the chart that the parent knows for this dimension; zero when it knows none.
    pub sent_version: u32,
}

/// How samples reach one tier.
pub struct TierCollection {
    /// None after collection ended.
    pub collector: Option<Box<dyn Collector>>,
    /// How many points of tier 0 make one of this tier.
    pub grouping: u32,
    pub next_end_time: Seconds,
    /// The point being built.
    pub building: StoragePoint,
    /// Complete, and stored a little later so that charts do not all write at once.
    pub completed: StoragePoint,
    pub flush_modulo: u16,
}

const _: () = assert!(STORAGE_TIERS <= u8::MAX as usize);
