// SPDX-License-Identifier: GPL-3.0-or-later
//! Connections, schemas, migrations and recovery of the SQLite databases.
//!
//! The daemon has three files in its cache directory: `netdata-meta.db` (hosts, charts, dimensions, alerts and the
//! Cloud alert queues), `context-meta.db` (contexts) and `ml.db` (trained models). This crate makes them ready for
//! use, exactly as the C daemon does, so a directory can be handed back and forth between the two:
//!
//! - [`init_library`] once per process;
//! - [`open_meta`], [`open_context`], [`open_ml`], each giving a [`Database`];
//! - [`open_alerts`] for `alerts.db`, a fourth file that C does not have;
//! - [`recover_meta`], [`compact_meta`], [`analyze_meta`] for the `-W sqlite-*` command line options.
//!
//! What is stored in the tables, and every query on them, belongs to the crates that use this one.
//!
//! # Writer model
//!
//! A [`Database`] has one connection that writes, shared behind a mutex ([`Database::lock`]). Whatever one holder of
//! the lock does inside [`Conn::transaction`] is one transaction, and other threads wait instead of getting
//! `SQLITE_BUSY`. The lock is not reentrant: pass the [`Conn`] down. Threads that only read at startup open their own
//! connection with [`Database::open_reader`].
//!
//! Who writes much takes the connection with [`Database::lock_last`] and gives it back when [`Database::is_turn_over`], so
//! that others never wait long. A commit does not wait for the disk when somebody copies the log apart
//! ([`Database::checkpoint_apart`]).
//!
//! A writer gives free pages back with [`Vacuum`]. The page cache statistics of the writing connection,
//! [`Database::cache_stat`], do not wait for the lock.
//!
//! At shutdown close the context database before the metadata database ([`Database::close`]).

mod alerts;
pub mod column;
mod conn;
mod database;
mod failure;
mod functions;
mod health_log;
mod library;
mod marker;
mod migrate;
mod open;
mod recover;
mod schema;
mod settings;
mod stats;
mod sys;
mod vacuum;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as system;

pub use alerts::{open_alerts, open_alerts_reader, set_alerts_aside};
pub use conn::Conn;
pub use database::{Database, Guard, ReaderError, Unavailable};
pub use failure::{InitFailure, Recovery};
pub use library::init_library;
pub use open::{
    Config, ContextInitError, Location, MlInitError, analyze_meta, compact_meta, open_context,
    open_meta, open_ml, recover_meta,
};
pub use rusqlite;
pub use settings::Settings;
pub use stats::{CacheStat, Counters, CountersSnapshot};
pub use sys::memory_used;
pub use vacuum::Vacuum;
