// SPDX-License-Identifier: GPL-3.0-or-later
//! What the daemon remembers in its databases about hosts, charts, dimensions, contexts and itself.
//!
//! The tables, columns and values of `netdata-meta.db` and `context-meta.db` are those of the C daemon, so that
//! both can use the same cache directory. `nd-sqlite` opens the files and creates the tables; this crate owns what
//! is in them, but for the alert tables (health) and `ml.db` (ML).
//!
//! # Use
//!
//! - A [`Store`] holds the two open databases.
//! - [`Store::reader`] gives a [`Reader`] with connections of its own, which streams what a start needs.
//! - Changes are [`Write`] values, applied in batches: [`Store::apply`], or [`Writer::submit`] for callers that
//!   must not wait for the disk.
//!   What a batch must hold, and what may be sent again after a failure, is at [`Write`].
//! - The [`Writer`] thread also runs the [`Maintenance`] of the databases.
//!
//! # Start
//!
//! 1. Apply [`Write::MachineGuidChanged`] with the GUID of this machine.
//! 2. [`Reader::for_each_archived_host`] makes the hosts, then the contexts are loaded host by host:
//!    [`Reader::for_each_context`], [`Reader::for_each_chart`], [`Reader::for_each_dimension`].
//! 3. [`Reader::for_each_node_id`] gives the node ids, [`Reader::for_each_dimension_id`] the ids that the storage
//!    engine knows.

#![forbid(unsafe_code)]

mod maintenance;
mod read;
mod rows;
mod store;
mod write;
mod writer;

pub use maintenance::{Limits, Maintenance};
pub use read::{LoadPolicy, Loaded, Reader};
pub use rows::{
    AgentEvent, ArchivedHost, Chart, ChartSummary, Context, Dimension, DimensionSummary, Host,
    Label,
};
pub use store::{DimensionData, DimensionRetention, Error, Store};
pub use write::Write;
pub use writer::{Failed, RejectReason, Rejected, Shutdown, Writer, WriterOptions};
