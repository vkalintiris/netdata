// SPDX-License-Identifier: GPL-3.0-or-later
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
};

use arc_swap::{ArcSwap, Guard};
use nd_base::{Algorithm, Microseconds, STORAGE_TIERS, Seconds, StoragePoint};
use nd_storage::{Collector, Metric};
use uuid::Uuid;

use crate::{Chart, DIMENSION_SLOTS, Slots, Text, flags::atomic_flags};

bitflags::bitflags! {
    /// The numbers are those of the C daemon, for logs and support tools.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct DimensionFlags: u32 {
        const OBSOLETE = 1;
        const METADATA_UPDATE = 1 << 1;
        const META_HIDDEN = 1 << 2;
        const ML_MODEL_LOAD = 1 << 3;
        /// As [`crate::ChartFlags::REMOVED`]. C has no number for it.
        const REMOVED = 1 << 31;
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
    /// One for each tier in use, shared with readers.
    pub metrics: Box<[Arc<dyn Metric>]>,
    pub latest: Latest,
    pub slots: Slots<DIMENSION_SLOTS>,
    /// The version of the chart that the parent knows for this dimension; zero when it knows none.
    pub sent_version: AtomicU32,
    pub(crate) info: ArcSwap<DimensionInfo>,
    pub(crate) flags: AtomicU32,
    /// Its place in [`crate::ChartCollection`], changed only under that lock.
    pub(crate) position: AtomicU32,
}

atomic_flags!(Dimension, DimensionFlags);

impl Dimension {
    pub fn info(&self) -> Guard<Arc<DimensionInfo>> {
        self.info.load()
    }
}

/// A value as the collector gave it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Collected {
    Integer(i64),
    Float(f64),
}

/// The latest values of a dimension, for alerts, exporters and queries. The fields are written one after the other, so a
/// reader may see a value and the time of the update before.
#[derive(Debug)]
pub struct Latest {
    stored: AtomicU64,
    collected: AtomicU64,
    is_float: AtomicBool,
    collected_time: AtomicU64,
}

impl Default for Latest {
    fn default() -> Self {
        Self {
            stored: AtomicU64::new(f64::NAN.to_bits()),
            collected: AtomicU64::new(0),
            is_float: AtomicBool::new(false),
            collected_time: AtomicU64::new(0),
        }
    }
}

impl Latest {
    /// NaN after a gap.
    pub fn stored(&self) -> f64 {
        f64::from_bits(self.stored.load(Relaxed))
    }
    pub fn collected(&self) -> Collected {
        let bits = self.collected.load(Relaxed);
        if self.is_float.load(Relaxed) {
            Collected::Float(f64::from_bits(bits))
        } else {
            Collected::Integer(bits.cast_signed())
        }
    }
    /// Zero when nothing was collected.
    pub fn collected_time(&self) -> Microseconds {
        self.collected_time.load(Relaxed)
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

impl Lane {
    pub(crate) fn zero(float: bool) -> Self {
        if float {
            Self::Float {
                collected: 0.0,
                last: 0.0,
                max: 0.0,
            }
        } else {
            Self::Integer {
                collected: 0,
                last: 0,
                max: 0,
            }
        }
    }
}

/// The collection state of one dimension. It lives in [`crate::ChartCollection`], under the lock of the chart.
pub struct DimensionCollection {
    pub dimension: Arc<Dimension>,
    /// By the algorithm in its description. A copy, because every sample asks.
    pub(crate) is_counter: bool,
    pub lane: Lane,
    pub updated: bool,
    /// The last accepted update of the chart lacked this dimension.
    pub previous_missing: bool,
    pub counter: u32,
    pub last_collected_time: Microseconds,
    pub calculated: f64,
    pub last_calculated: f64,
    pub last_stored: f64,
    pub tiers: Box<[TierCollection]>,
    /// The higher tiers got what the lower ones had when collection started.
    pub backfilled: bool,
}

impl DimensionCollection {
    /// Shows the values of this update to those who do not collect. Call it at the end of each update.
    pub fn publish(&self) {
        let latest = &self.dimension.latest;
        let (bits, is_float) = match self.lane {
            Lane::Integer { last, .. } => (last.cast_unsigned(), false),
            Lane::Float { last, .. } => (last.to_bits(), true),
        };
        latest.stored.store(self.last_stored.to_bits(), Relaxed);
        latest.collected.store(bits, Relaxed);
        latest.is_float.store(is_float, Relaxed);
        latest
            .collected_time
            .store(self.last_collected_time, Relaxed);
    }
}

/// How samples reach one tier.
pub struct TierCollection {
    /// None after collection ended.
    pub collector: Option<Box<dyn Collector>>,
    /// How many points of tier 0 make one of this tier.
    pub grouping: u32,
    pub next_end_time: Seconds,
    /// The point being built. `UNSET` while it has no sample: an `Option` would make what every sample reads larger.
    pub building: StoragePoint,
    pub(crate) completed: Completed,
    pub flush_modulo: u16,
}

/// The last complete point of a tier. It is stored a little later, so that charts do not all write at once.
pub(crate) struct Completed {
    /// The end of the point that waits. Zero while none does.
    end: Seconds,
    /// In a box because every sample reads what lies around it, and seldom this. The box stays, so that samples do not
    /// allocate; the lowest tier needs none.
    point: Option<Box<StoragePoint>>,
}

impl Completed {
    pub fn new(grouping: u32) -> Self {
        Self {
            end: 0,
            point: (grouping > 1).then(|| Box::new(StoragePoint::UNSET)),
        }
    }
    /// It ends at `end`, the end of its window, and not with the last sample that is in it.
    pub fn put(&mut self, point: StoragePoint, end: Seconds) {
        // a higher tier has no box yet when each of its points is one of tier 0
        let place = self
            .point
            .get_or_insert_with(|| Box::new(StoragePoint::UNSET));
        **place = StoragePoint {
            end_time: end,
            ..point
        };
        self.end = end;
    }
    pub fn waits_since_before(&self, time: Seconds) -> bool {
        self.end != 0 && self.end < time
    }
    pub fn take(&mut self) -> Option<&StoragePoint> {
        (std::mem::take(&mut self.end) != 0)
            .then_some(self.point.as_deref())
            .flatten()
    }
}

const _: () = assert!(STORAGE_TIERS <= u8::MAX as usize);
