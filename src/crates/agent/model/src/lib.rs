// SPDX-License-Identifier: GPL-3.0-or-later
//! The live data of the daemon: [`Hosts`] own [`Host`]s, which own [`Chart`]s, which own [`Dimension`]s.
//!
//! - Objects are shared as `Arc`. Removing one from its index ends its life for new readers; those who hold it finish.
//! - Descriptions are immutable snapshots that are swapped, and the latest values are published in [`Latest`], so readers
//!   never wait for a collector.
//! - All state that collection changes is in [`ChartCollection`], behind one lock per chart.
//! - Subsystems above this crate keep their own data in the [`Slots`] of an object and learn of changes by [`Hooks`].
//!
//! Locks are taken in this order: index of hosts, collection of a chart, index of charts, dimensions of a chart. The
//! indexes are private to the crate and are never held while a hook runs or while an engine works.
//!
//! Collection and removal: an object is made obsolete, revived and removed only under the collection lock of its chart.
//! The remover checks again under the lock, sets [`ChartFlags::REMOVED`] and ends the collectors, and then takes the
//! object out of the index. Whoever kept an object from before looks at that flag after locking, and when it is set
//! looks the object up again or creates it.

mod chart;
mod dimension;
mod flags;
mod hooks;
mod host;
mod hosts;
mod labels;
mod lifetime;
mod slots;
mod text;
mod variables;

pub use chart::{Chart, ChartCollection, ChartFlags, ChartInfo, OwnedCollectionGuard};
pub use dimension::{
    Collected, Dimension, DimensionCollection, DimensionFlags, DimensionInfo, Lane, Latest,
    TierCollection,
};
pub use hooks::{Hooks, UpdateStream};
pub use host::{Host, HostFlags, HostInfo, HostTier};
pub use hosts::{Backfill, Hosts, Settings};
pub use labels::{Label, LabelFilter, LabelSource, LabelSummary, Labels};
pub use lifetime::{Connection, ConnectionGuard, HostPin, HostRemoval};
pub use slots::{ALL_SLOTS, DIMENSION_SLOTS, SlotId, Slots};
pub use text::Text;
pub use variables::Variables;
