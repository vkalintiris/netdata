// SPDX-License-Identifier: GPL-3.0-or-later
//! The databases of the Agent. Each has a module, whose functions speak of what is stored and not of SQL:
//!
//! - [`alerts`]: `alerts.db`, the alerts of `alerts.d`.
//! - [`meta`]: `netdata-meta.db`. C makes this file, and has a part of it. Whose turn it is to write, and the copying of its log, are
//!   here. [`nodes`]: the nodes, and what Cloud knows them by. [`charts`]: the charts of all nodes, to read. [`scan`]: METASYNC
//!   stores them. [`health`]: the alerts, their history and what Cloud gets of them. [`events`]: how long the starts and ends of
//!   the Agent took. `cleanup`: deletes what the Agent has no use for. `registry`: the UUIDs of all dimensions.
//! - [`contexts`]: `context-meta.db`, the contexts of all nodes.
//! - [`models`]: `ml.db`, the trained models of machine learning.
//!
//! `AGENTS.md` says how a database is added.
//!
//! A file is written by one connection, and all that one piece of work writes is one transaction. Whoever reads has a connection
//! of its own and does not wait for the writer.
#![deny(
    clippy::missing_safety_doc,
    clippy::undocumented_unsafe_blocks,
    improper_ctypes,
    unsafe_op_in_unsafe_fn
)]

pub mod alerts;
pub mod charts;
mod checkpoints;
mod cleanup;
mod connection;
pub mod contexts;
mod database;
pub mod events;
mod failure;
pub mod health;
pub mod interface;
mod loose;
pub mod meta;
pub mod models;
pub mod nodes;
mod registry;
pub mod scan;
mod settings;
mod told;
mod turns;
mod work;

pub use failure::Failure;
