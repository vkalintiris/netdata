// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the daemon about itself.
//!
//! The daemon makes one [`Pulse`] and calls [`Pulse::collect`] every `[pulse] update every` seconds, from one thread, with a
//! [`nd_collect::HostSink`] of the local host. It does not do so when `[plugins] netdata pulse = no`.
//!
//! - What the daemon counts as it happens goes into the [`Counters`] of [`Pulse::counters`].
//! - What engines count goes into [`Figures`], filled before each call. Hosts, tiers and the process are read here.
//! - Streaming is asked through the trait [`Streaming`].
//! - Exporting reports and machine learning come at their own pace: [`ExportingCharts`] and [`MlCharts`].
//!
//! The charts of StatsD about itself are in what `nd_statsd::Statsd::flush` gives, and those of the cgroups discovery are
//! made by `nd-collect`.
//!
//! Nothing here waits for a lock that collection holds. [`Pulse::collect`] asks the storage engines for their figures,
//! which can wait for the disk, so call it on a thread that may block.
//!
//! # What the caller must also do
//!
//! - Make the [`Pulse`] when the daemon starts, because the uptime counts from then.
//! - Name threads so that [`subsystem_of`] knows them. The others count as `other`.
//! - Call [`ExportingCharts::update`] for each report of exporting, and [`ExportingCharts::update_main`] for its
//!   processor time.
//! - Call [`MlCharts::host`] after each detection of a host, and [`MlCharts::forget_removed`] after each round.
//!
//! To read the code, begin with [`Pulse::collect`].

#![cfg_attr(not(windows), forbid(unsafe_code))]
// the calls of Windows, in the module `windows` alone
#![deny(unsafe_code)]

mod counters;
mod daemon;
mod direct;
mod exporting;
mod figures;
mod load;
mod ml;
mod process;
mod storage;
mod streaming;
mod table;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as system;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
use windows as system;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use nd_collect::Cx;
use nd_model::Hosts;

pub use counters::{Counters, QuerySource};
pub use exporting::ExportingCharts;
pub use figures::{Cloud, Dbengine, Failures, Figures, Memory, Ml, Queried, Queue, Runtime};
pub use ml::MlCharts;
pub use process::{SUBSYSTEMS, subsystem_of};
pub use streaming::{Child, ChildSession, Outbound, ParentLink, Refused, Streaming};

pub struct Pulse {
    hosts: Arc<Hosts>,
    extended: bool,
    counters: Arc<Counters>,
    daemon: daemon::Charts,
    load: load::Charts,
    storage: storage::Charts,
    streaming: streaming::Charts,
}

impl Pulse {
    /// `extended` is `[pulse] extended`. The uptime counts from this call, so make it when the daemon starts. `counters` are
    /// those that the web server, the query engine and Cloud have.
    pub fn new(hosts: Arc<Hosts>, extended: bool, counters: Arc<Counters>) -> Self {
        Self::of(Box::new(process::Own), hosts, extended, counters)
    }

    fn of(
        source: Box<dyn process::Source>,
        hosts: Arc<Hosts>,
        extended: bool,
        counters: Arc<Counters>,
    ) -> Self {
        let tables = table::Tables::new();
        Self {
            hosts,
            extended,
            counters,
            daemon: daemon::Charts::new(&tables, source),
            load: load::Charts::new(&tables),
            storage: storage::Charts::new(&tables),
            streaming: streaming::Charts::new(&tables),
        }
    }

    /// For the hooks of the web server, the query engine, Cloud and the loops of the daemon.
    pub fn counters(&self) -> &Arc<Counters> {
        &self.counters
    }

    /// Updates all charts. `streaming` is None when the daemon has no streaming.
    pub fn collect(&mut self, cx: &Cx<'_>, figures: &Figures, streaming: Option<&dyn Streaming>) {
        let extended = self.extended;
        let streamed = self.streaming.collect(cx, &self.hosts, streaming, extended);
        self.load
            .collect(cx, &self.hosts, &self.counters, figures, streamed, extended);
        self.storage.collect(cx, &self.hosts, figures, extended);
        // last, so that the memory it charts includes what the others took
        self.daemon.collect(cx, &self.counters, figures, extended);
    }
}
