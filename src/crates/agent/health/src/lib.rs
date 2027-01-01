// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of `health.d`: evaluation, history, notifications, silencing and configuration.
//!
//! [`Health`] has all of it. The engine (`netdata_health_engine`) decides what an alert does; this crate gives it the charts of
//! `nd-model`, the queries of `nd-query` and the time, and carries out what it decides: it stores the events in
//! `netdata-meta.db`, runs the notification script, queues the events for Netdata Cloud and answers the API. The alerts of
//! `alerts.d` are in `nd-alerts`, see [`OtherAlerts`].
//!
//! # Use
//!
//! 1. [`Health::new`], with the hosts of the model, of which there is none yet: their hooks need this value.
//! 2. Forward the events of the model ([`Health::host_changed`] and the methods next to it) and of the receiver
//!    ([`Health::child_connected`], [`Health::child_disconnected`]). Some wait for an evaluation; their docs say so.
//! 3. [`Health::load`] once. It blocks.
//! 4. [`Health::run`] on a thread of its own; [`Health::stop`] ends it.
//! 5. [`Health::clean_logs`] each hour, or the log in the database grows without limit.
//! 6. [`Health::tell_cloud`] from one thread, each second while Cloud is online.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod answers;
mod busy;
mod clock;
mod cloud;
mod configuration;
mod definitions;
mod health;
mod host;
mod life;
mod log;
mod messages;
mod node;
mod others;
pub mod page;
#[cfg(test)]
mod player;
mod round;
mod rules;
mod scripts;
mod settings;
mod shown;
mod silencers;
mod sql;
#[cfg(test)]
mod tests;
mod told;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use answers::{
    AlertOfTransition, Counted, HistoryQuestion, List, NoAnswer, NodeCounts, ShownAlert,
};
pub use clock::{Clock, SystemClock};
pub use cloud::{Change, Cloud, Delivery, Shown as CloudState, ToCloud};
pub use health::{Child, Health, Parts};
pub use log::end_deleted_charts;
pub use others::{OtherAlerts, Sums, Which};
pub use page::Page;
pub use round::Rounds;
pub use scripts::{Processes, STOPPED, Script, Scripts};
pub use settings::{Paths, Settings};
pub use shown::{ChartCounts, Counts, Versions};
