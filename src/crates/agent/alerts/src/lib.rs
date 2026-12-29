// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts of alerts.d: PromQL rules, their schedule, state, notifications and configuration.
//!
//! The daemon makes one [`Alerts`], gives it all that it needs through [`Daemon`], calls [`Alerts::load`] and has a
//! thread call [`Alerts::run`]. What a rule means is in the crate `netdata-alert-rules`.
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
mod store;
mod transition;
mod trial;

pub use cloud::{Change, CloudTables, Held};
pub use daemon::{Daemon, Options, Sender};
pub use entry::{Alerts, Snapshot};
pub use figures::Figures;
pub use log::{OtherAlerts, Sums, Which};
pub use nodes::Node;
pub use place::Chart;
pub use prometheus::{AlertJson, Data, Endpoint, Filter, GroupJson, Map, RuleJson, State, write};
pub use schedule::Clocks;
pub use script::{Processes, STOPPED, Script, Scripts};

/// What the answers of the daemon about alerts of both kinds are written from.
pub use netdata_health_engine::answers;
