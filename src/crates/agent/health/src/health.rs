// SPDX-License-Identifier: GPL-3.0-or-later
//! [`Health`], the engine of `health.d` as the daemon holds it: what it needs ([`Parts`]), its start and stop, and what it is
//! told about hosts, charts and children. The evaluation itself is in `round.rs` and `node.rs`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::Duration;

use nd_base::DbMode;
use nd_base::lock;
use nd_model::{Chart, Host, HostFlags, Hosts};
use nd_sqlite::Database;

use crate::busy::{Busy, Db};
use crate::clock::{Clock, EngineTime};
use crate::cloud::{self, Cloud};
use crate::configuration::State;
use crate::definitions::Definitions;
use crate::life::Changes;
use crate::log::Waiting;
use crate::messages::Messages;
use crate::others::OtherAlerts;
use crate::page::Page;
use crate::rules::RuleSet;
use crate::settings::Settings;
use crate::silencers::Silenced;
use crate::sql::Refused;
use nd_process::scripts::Scripts;

/// What the alerts need of the daemon.
pub struct Parts {
    pub settings: Settings,
    pub clock: Arc<dyn Clock>,
    /// Kept as a `Weak`, because their hooks have the alerts.
    pub hosts: Arc<Hosts>,
    /// `netdata-meta.db`.
    pub database: Arc<Database>,
    pub scripts: Arc<dyn Scripts + Send + Sync>,
    /// `Arc::new(())` without dynamic configuration, and without Netdata Cloud.
    pub page: Arc<dyn Page>,
    pub cloud: Arc<dyn Cloud>,
}

/// The alerts of `health.d` of all hosts.
///
/// The daemon makes one, tells it of the hosts and charts from the hooks of the model (the methods with their names), calls
/// [`load`](Self::load), and gives [`run`](Self::run) a thread. Any thread may ask for the alerts: no reader waits for an
/// evaluation.
///
/// The order of the locks: the configuration, then the engine of a host, then the others, of which nobody holds two but the
/// queue of the messages and the database. The lock of a chart comes after the engine: who has it only tries the engine.
pub struct Health {
    pub(crate) settings: Settings,
    pub(crate) clock: Arc<dyn Clock>,
    database: Arc<Database>,
    pub(crate) busy: Busy,
    pub(crate) scripts: Arc<dyn Scripts + Send + Sync>,
    pub(crate) page: Arc<dyn Page>,
    pub(crate) cloud: Arc<dyn Cloud>,
    others: OnceLock<Arc<dyn OtherAlerts>>,
    hosts: Weak<Hosts>,
    /// When the daemon did, in seconds since 1970.
    pub(crate) started: i64,

    pub(crate) configuration: Mutex<State>,
    pub(crate) rules: Mutex<Arc<RuleSet>>,
    pub(crate) definitions: Definitions,
    pub(crate) silencers: Silenced,
    pub(crate) messages: Messages,
    /// Events from outside a pass that have to be saved, of all nodes.
    pub(crate) waiting: Mutex<Vec<Waiting>>,
    pub(crate) for_cloud: cloud::Shared,
    pub(crate) engine_time: EngineTime,
    /// The number of the next chart.
    pub(crate) next_chart: AtomicU64,
    /// The number of the last round over all hosts.
    pub(crate) round: AtomicU64,
    #[cfg(test)]
    pub(crate) probe: crate::tests::harness::Probe,
    has_ended: AtomicBool,
    end: (Mutex<()>, Condvar),
}

impl Health {
    pub fn new(parts: Parts) -> Arc<Self> {
        Self::new_cyclic(|_| parts)
    }

    /// For a [`Page`] that calls the alerts back. `parts` gets them before they can be used.
    pub fn new_cyclic(parts: impl FnOnce(&Weak<Self>) -> Parts) -> Arc<Self> {
        Arc::new_cyclic(|me| Self::with(parts(me)))
    }

    fn with(parts: Parts) -> Self {
        let Parts {
            settings,
            clock,
            hosts,
            database,
            scripts,
            page,
            cloud,
        } = parts;
        Self {
            settings,
            started: (clock.realtime_us() / 1_000_000) as i64,
            busy: Busy::new(clock.clone()),
            clock,
            database,
            scripts,
            page,
            cloud,
            others: OnceLock::new(),
            hosts: Arc::downgrade(&hosts),
            configuration: Mutex::default(),
            rules: Mutex::default(),
            definitions: Definitions::default(),
            silencers: Silenced::default(),
            messages: Messages::default(),
            waiting: Mutex::default(),
            for_cloud: cloud::Shared::default(),
            engine_time: EngineTime::default(),
            next_chart: AtomicU64::new(1),
            round: AtomicU64::new(0),
            #[cfg(test)]
            probe: crate::tests::harness::Probe::default(),
            has_ended: AtomicBool::new(false),
            end: (Mutex::new(()), Condvar::new()),
        }
    }

    /// Connects the alerts of `alerts.d`. Only the first call counts. It is late because they need these alerts.
    pub fn set_others(&self, others: Arc<dyn OtherAlerts>) {
        self.others.get_or_init(|| others);
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// `None` when the model is gone.
    pub(crate) fn hosts(&self) -> Option<Arc<Hosts>> {
        self.hosts.upgrade()
    }

    /// `None` when `alerts.d` is off, or not open yet.
    pub(crate) fn others(&self) -> Option<&dyn OtherAlerts> {
        self.others.get().map(|others| &**others)
    }

    /// The time of day in microseconds.
    pub(crate) fn clock_us(&self) -> u64 {
        self.clock.realtime_us()
    }

    pub(crate) fn clock(&self) -> i64 {
        (self.clock_us() / 1_000_000) as i64
    }

    /// The clock of the engine: see [`EngineTime`].
    pub(crate) fn engine_clock(&self) -> i64 {
        self.engine_time.of_stored(self.clock())
    }

    /// With the writing connection, which `work` must not ask for again.
    pub(crate) fn with_database<T>(
        &self,
        work: impl FnOnce(Db<'_>) -> Result<T, Refused>,
    ) -> Result<T, Refused> {
        match self.database.lock() {
            Ok(conn) => work(Db::new(&conn, &self.busy)),
            Err(error) => {
                tracing::debug!("HEALTH: the metadata database is not there: {error}");
                Err(Refused)
            }
        }
    }

    /// With a connection of its own, for what takes long. A database in memory has only one.
    pub(crate) fn with_reader<T>(
        &self,
        work: impl FnOnce(Db<'_>) -> Result<T, Refused>,
    ) -> Result<T, Refused> {
        match self.database.open_reader() {
            Ok(conn) => work(Db::new(&conn, &self.busy)),
            Err(_) => self.with_database(work),
        }
    }

    /// Nothing long may go on when the daemon ends.
    pub(crate) fn is_running(&self) -> bool {
        !self.has_ended.load(Ordering::Acquire)
    }

    /// Ends [`run`](Self::run), and all that takes long. It does not wait.
    pub fn stop(&self) {
        let _end = lock(&self.end.0);
        if !self.has_ended.swap(true, Ordering::AcqRel) {
            self.busy.end();
        }
        self.end.1.notify_all();
    }

    /// Returns at once when the daemon ends.
    pub(crate) fn sleep(&self, time: Duration) {
        let end = lock(&self.end.0);
        if self.is_running() {
            // woken early it only looks once more
            drop(self.end.1.wait_timeout(end, time));
        }
    }
}

/// What the hooks of the model tell. None of these waits for an evaluation but those that say so.
impl Health {
    /// From now on the charts of the host can get alerts, unless it is archived. A host that this daemon collects itself is switched
    /// on; a child is by [`child_connected`](Self::child_connected).
    pub fn host_changed(&self, host: &Arc<Host>) {
        self.note_labels(host);
        // This can be told late, when somebody archives or removes the host: that cannot begin while it is kept, and the flags
        // say whether it was before.
        let Some(host) = host.pin() else {
            return;
        };
        let gone = HostFlags::ARCHIVED | HostFlags::REMOVED;
        if !host.flags().intersects(gone) {
            self.open(&host);
        }
    }

    /// An archived host is about to be collected again. It has its new description, but the flag `ARCHIVED` until this ends.
    pub fn host_revived(&self, host: &Arc<Host>) {
        self.note_labels(host);
        self.open(host);
    }

    fn open(&self, host: &Arc<Host>) {
        self.of_host(host).open();
        if host.is_localhost || host.is_virtual() {
            self.switch(host, true);
        }
    }

    /// The other changes of a host are not about its alerts. In C any label counts, so all alerts are made anew when the first
    /// child connects (`_is_parent`).
    fn note_labels(&self, host: &Arc<Host>) {
        let of = self.of_host(host);
        let mut seen = lock(&of.labels);
        let labels = Arc::clone(&host.labels());
        let before = seen.replace(labels.clone());
        if before.is_some_and(|before| self.rules().use_changed(&before, &labels)) {
            of.life.note(Changes::LABELS);
        }
    }

    /// Removes all alerts of the host, and the log in memory. The host gets no new alerts until it is revived. The messages that wait
    /// for a script are still sent: they are decided, and in C their scripts would run already. It waits for the evaluation of the
    /// host.
    pub fn host_archiving(&self, host: &Arc<Host>) {
        self.with_node(host, |node| node.detach_all(true));
    }

    /// Created, revived, made obsolete, or described differently.
    pub fn chart_changed(&self, chart: &Arc<Chart>) {
        if let Some(host) = chart.host.upgrade() {
            let of = self.of_host(&host);
            of.add_chart(chart, &self.of_chart(chart));
            of.life.note(Changes::CHART);
        }
    }

    /// Called with the lock of the chart.
    pub fn chart_removed(&self, chart: &Arc<Chart>) {
        if let Some(host) = chart.host.upgrade() {
            self.with_node(&host, |node| {
                node.of.chart_leaves(chart, &self.of_chart(chart));
                node.end_left();
            });
        }
    }

    /// Says whether the host may have alerts. It has none without a database, or when nobody wants alerts.
    pub fn switch(&self, host: &Host, is_on: bool) {
        let may_be_on = self.settings.is_on && host.mode != DbMode::None;
        self.of_host(host).life.switch(is_on && may_be_on);
    }
}

/// What `stream.conf` says of the alerts of a child.
#[derive(Clone, Copy, Debug)]
pub struct Child {
    pub is_on: bool,
    /// Seconds without an evaluation after it connected.
    pub delay: i64,
    /// Seconds that the database keeps its events.
    pub log_retention: u32,
}

/// What the receiver of a child tells.
impl Health {
    /// A child has connected. The receiver of the connection before has told of its end.
    pub fn child_connected(&self, host: &Arc<Host>, child: &Child) {
        let of = self.of_host(host);
        of.life.see(self.round.load(Ordering::Relaxed));
        if child.is_on && child.delay > 0 {
            of.life
                .postpone(self.engine_clock().saturating_add(child.delay));
        }
        of.life.set_log_retention(child.log_retention);
        self.switch(host, child.is_on);
    }

    /// A child has gone, and the host is not collected any more. All its alerts end, if it had any (`Child::is_on`). It waits for
    /// the evaluation of the host.
    pub fn child_disconnected(&self, host: &Arc<Host>, has_alerts: bool) {
        self.with_node(host, |node| {
            node.of.life.see(self.round.load(Ordering::Relaxed));
            if has_alerts {
                // before its alerts end: from now on nobody can give it new ones, for example when a user edits a rule
                node.of.life.switch(false);
                node.leave_all();
            }
        });
    }

    /// How many rounds there were since the host was evaluated, came or went. The cleanup of orphans waits for some.
    pub fn rounds_since_seen(&self, host: &Host) -> u64 {
        let round = self.round.load(Ordering::Relaxed);
        self.of_host(host).life.rounds_since_seen(round)
    }

    /// Whether the host may have alerts. Netdata Cloud and other nodes are told of it.
    pub fn is_host_on(&self, host: &Host) -> bool {
        self.of_host(host).life.is_on()
    }

    /// No alert of the host is evaluated before this time. 0 if there is no delay.
    pub fn postponed_until(&self, host: &Host) -> i64 {
        let until = self.of_host(host).life.postponed_until();
        self.engine_time.time_of_day(until)
    }

    /// Deletes the entries of the logs that are older than their retention. The daemon does it each hour. A child that did not
    /// connect since the start has the retention of `netdata.conf`: only then `stream.conf` says another one.
    pub fn clean_logs(&self) {
        for host in self.hosts().map(|hosts| hosts.all()).unwrap_or_default() {
            if !self.is_running() {
                return;
            }
            if let Some(host) = host.pin() {
                let of = self.of_host(&host);
                let retention = match of.life.log_retention() {
                    0 => self.settings.log_retention,
                    own => own,
                };
                of.log.clean(self, retention);
            }
        }
    }
}
