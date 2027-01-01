// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts of alerts.d: PromQL rules, their schedule, state, notifications and configuration.
//!
//! The daemon makes one [`Alerts`], gives it all that it needs through [`Daemon`], calls [`Alerts::load`] and has a
//! thread call [`Alerts::run`]. What a rule means is in the crate `netdata-alert-rules`.
//!
//! # The order at the start
//!
//! 1. [`Alerts::load`], which tells the dynamic configuration of the alerts in the files.
//! 2. The dynamic configuration gives back, with [`Alerts::configure`], all that it saved.
//! 3. The daemon calls [`Alerts::replay_ended`]. **No rule runs before this call**, so a daemon that forgets it has no
//!    alerts of `alerts.d`; the log says so after a minute. Step 2 MUST be complete at the call: a rule of the user that
//!    comes later has its raised alerts told as ended, and then raised again.
//!
//! [`Alerts::run`] can be started at any time. When `alerts.db` can neither be written nor read, the rules wait for it
//! for up to a minute. At the end, [`Alerts::stopper`] stops a long run without a wait, and [`OtherAlerts::stop`] stores.
//!
//! After that minute the rules run without the database, and what it has is kept apart. Alerts that were told as raised
//! and ended meanwhile are never cleared at the receiver.
//!
//! # Queries that take long
//!
//! The rules run one after the other. After [`Alerts::run_slow_apart`], a query that takes longer than that time runs on the
//! threads that call [`Alerts::run_slow`], and the others go on.
//! Its rule judges each answer once; between two answers its alerts stay as they are, and the rows of nodes that stopped
//! meanwhile do not count.
//!
//! # What the daemon connects
//!
//! - [`Daemon::page`]: the dynamic configuration; what users do there goes to [`Alerts::configure`].
//! - [`OtherAlerts`]: what the alerts of `health.d` and their API ask of these.
//! - [`CloudTables`]: the tables and queues of the alerts of `health.d`, into which the messages for Cloud go.
//! - [`Alerts::respond`] for `/api/v1/rules` and `/api/v1/alerts`, [`Alerts::figures`] for the charts of the daemon.
//!
//! # Origin of the code
//!
//! The runtime comes from the branch `sjr-health` at revision `5e09cda807`, crates `netdata-alerts` and
//! `netdata-database`. The files keep their names, so that later changes of the branch can be merged; each says what it
//! comes from and what differs. `config`, `definition`, `files`, `form`, `mail`, `nodes`, `place`, `prometheus`,
//! `published`, `schedule`, `transition` and `trial` are nearly unchanged.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod cloud;
mod config;
mod daemon;
mod database;
mod definition;
mod entry;
mod figures;
mod files;
mod form;
mod log;
mod mail;
mod nodes;
pub mod page;
mod place;
mod post;
mod prometheus;
mod published;
mod readers;
mod schedule;
mod script;
mod slow;
mod store;
mod transition;
mod trial;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use cloud::{Change, CloudTables, Held};
pub use daemon::{Daemon, Options, Sender};
pub use entry::{Alerts, Snapshot, Stopper};
pub use figures::Figures;
pub use log::{OtherAlerts, Sums, Which};
pub use nodes::Node;
pub use place::Chart;
pub use prometheus::{AlertJson, Data, Endpoint, Filter, GroupJson, Map, RuleJson, State, write};
pub use schedule::Clocks;
pub use script::{Processes, STOPPED, Script, Scripts};

/// What the answers of the daemon about alerts of both kinds are written from.
pub use netdata_health_engine::answers;
