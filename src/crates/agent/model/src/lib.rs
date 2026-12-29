// SPDX-License-Identifier: GPL-3.0-or-later
//! The live data of the daemon: [`Hosts`] own [`Host`]s, which own [`Chart`]s, which own [`Dimension`]s.
//!
//! - Objects are shared as `Arc`. Removing one from its index ends its life for new readers; those who hold it finish.
//! - Descriptions are immutable snapshots that are swapped, so readers never wait for a collector.
//! - All state that collection changes is in [`Chart::collection`], behind one lock per chart.
//! - Subsystems above this crate keep their own data in the [`Slots`] of an object and learn of changes by [`Hooks`].

mod chart;
mod dimension;
mod hooks;
mod host;
mod hosts;
mod labels;
mod slots;
mod text;

pub use chart::{Chart, ChartCollection, ChartFlags, ChartInfo};
pub use dimension::{
    Dimension, DimensionCollection, DimensionFlags, DimensionInfo, Lane, TierCollection,
};
pub use hooks::Hooks;
pub use host::{Host, HostFlags, HostInfo};
pub use hosts::Hosts;
pub use labels::{Label, LabelSource, Labels};
pub use slots::{SlotId, Slots};
pub use text::Text;
