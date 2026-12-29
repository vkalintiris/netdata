// SPDX-License-Identifier: GPL-3.0-or-later
//! The databases of the Agent. Each has a module, whose functions speak of what is stored and not of SQL:
//!
//! - [`alerts`]: `alerts.db`, the alerts of `alerts.d`.
//! - [`models`]: `ml.db`, the trained models of machine learning.
//!
//! C still has the others. `AGENTS.md` says how a database is added.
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
mod connection;
mod database;
mod failure;
pub mod interface;
mod loose;
pub mod models;
mod settings;
mod told;
mod work;

pub use failure::Failure;
