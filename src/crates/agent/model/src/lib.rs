// SPDX-License-Identifier: GPL-3.0-or-later
//! The live data of the daemon: [`Hosts`] own [`Host`]s, which own [`Chart`]s, which own [`Dimension`]s.
//!
//! - Objects are shared as `Arc`. Removing one from its index ends its life for new readers; those who hold it finish.
//! - Descriptions are immutable snapshots that are swapped, and the latest values are published in [`Latest`], so readers
//!   never wait for a collector.
//! - All state that collection changes is in [`ChartCollection`], behind one lock per chart. Samples go in by [`collect`].
//! - Subsystems above this crate keep their own data in the [`Slots`] of an object and learn of changes by [`Hooks`].
//!
//! Locks are taken in this order: index of hosts, collection of a chart, index of charts, dimensions of a chart. The
//! indexes are private to the crate and are never held while a hook runs or while an engine works. Neither is the lock of a
//! host that decides who collects it: it is taken before the index of charts, and never with a chart locked.
//!
//! # Changing objects while others use them
//!
//! 1. A chart and its dimensions are described, made obsolete, revived and removed only under the collection lock of the
//!    chart. Its collectors run only under it too.
//! 2. Whoever removes sets the flag `REMOVED`, ends the collectors, tells the subsystems and takes the object out of the
//!    index, all without giving the lock back. So whoever gets the lock and finds the flag knows that the index does not
//!    have the object any more: looking it up again, or defining it again, finds or makes another one. No sample goes to
//!    an object that is in no index: the updates of [`collect`] look at the flag after locking, and find the dimensions that
//!    their callers kept from before by [`ChartCollection::dimension_mut`].
//! 3. An identity (UUID) belongs to a place in the index. A new chart enters the index only when no other has its id, and
//!    then the collectors of the one before have ended. Dimensions are made under the lock of their chart. So a metric
//!    never has two collectors.
//! 4. The cleanup looks at an object under the lock again, so what was revived or collected meanwhile stays. It does not
//!    wait for a locked chart: that one is in use, and can wait for the next cleanup.
//! 5. An archived host takes no new charts: its index is closed under the index lock before the charts go, and opens when
//!    somebody defines the host again and the hook `host_revived` has ended. The index of a host whose collection ended
//!    stays closed.
//! 6. A host is archived or removed with a [`HostRemoval`], brought to life with a [`HostPin`], and never both at once.
//!    Whoever gets the removal looks again whether the host can go. A host leaves the index before it is gone for good,
//!    and only then another one can take its identity. It has the flag `REMOVED` before subsystems hear of it.
//! 7. A host has one owner: this daemon, a child from [`HostPin::attach`] to [`Host::detach`], or a plugin from
//!    [`HostPin::claim_virtual`] to [`Host::release_virtual`]. Only the owner describes the host. An owner is gone when all
//!    its work is done, and nobody waits for that except the one who ends it: others get [`HostError::Busy`]. When a child
//!    attaches, the charts of the one before are obsolete.
//! 8. Subsystems are told of changes after the lock was given back, and of removals under it. See [`Hooks`] for what that
//!    means to them.

#![cfg_attr(not(test), forbid(unsafe_code))]

mod chart;
pub mod collect;
mod dimension;
mod flags;
mod hooks;
mod host;
mod hosts;
mod labels;
mod lifetime;
mod points;
mod slots;
#[cfg(test)]
mod stress;
#[cfg(test)]
mod testing;
mod text;
mod variables;

pub use chart::{
    Chart, ChartCollection, ChartFlags, ChartInfo, ChartSpec, DefineError, DimensionSpec,
    OwnedCollectionGuard,
};
pub use dimension::{
    Collected, Dimension, DimensionCollection, DimensionFlags, DimensionInfo, Lane, Latest,
    TierCollection,
};
pub use hooks::{Hooks, UpdateStream};
pub use host::{
    Host, HostData, HostFlags, HostInfo, HostLabels, HostStatus, HostTier, IngestStatus,
    IngestType, Replicating, expand_variables,
};
pub use hosts::{
    AlreadyConnected, Backfill, CleanupReport, Counts, HostError, HostSpec, Hosts, Settings,
    TierLimits, TierReport, machine_guid,
};
pub use labels::{Label, LabelFilter, LabelSource, LabelSummary, Labels};
pub use lifetime::{Connection, ConnectionGuard, HostPin, HostRemoval};
pub use slots::{ALL_SLOTS, DIMENSION_SLOTS, SlotId, Slots};
pub use text::Text;
pub use variables::Variables;
