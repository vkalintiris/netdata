// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of one host: its engine, its log, and what others see of them.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};

use indexmap::IndexMap;
use nd_model::{Chart, ChartFlags, Host, HostFlags, IngestStatus, Labels, SlotId, Text};
use nd_query::Evaluator;
use netdata_health_engine::engine::{ChartId, Engine, Explained, Node, Pass, Reminder};

use crate::Health;
use crate::cloud;
use crate::health::lock;
use crate::life::{Changes, Life};
use crate::log::NodeLog;
use crate::node::{Agent, Letters, who};
use crate::shown::{self, Alerts, Counts, Picture};
use crate::sql::{Id, Refused};

type Alarms = Engine<Arc<Picture>>;

/// What a host keeps for its alerts.
///
/// Nobody who has the lock of a chart waits for the engine, since the engine waits for charts. Who removes a chart notes it
/// (`left`), and then deletes its alerts if nobody has the engine. If somebody has it, they do that when they let go of it. The
/// flag `REMOVED` is set by then, so the chart gets no alert after that.
#[derive(Default)]
pub(crate) struct HostHealth {
    /// Only for `with_engine` and `end_left`.
    engine: Mutex<Alarms>,
    /// Charts that were removed and may still have alerts.
    left: Mutex<Vec<Arc<Chart>>>,
    charts: Mutex<Charts>,
    /// The charts of the host may get alerts. It is set to false under the lock of the engine.
    is_open: AtomicBool,
    pub(crate) alerts: Alerts,
    pub(crate) log: Arc<NodeLog>,
    pub(crate) life: Life,
    pub(crate) cloud: cloud::Node,
    /// The labels of the host that were seen last.
    pub(crate) labels: Mutex<Option<Arc<Labels>>>,
}

/// The charts of a host, for the engine. It names a chart by its number, and asks for those of a context.
#[derive(Default)]
struct Charts {
    by_number: HashMap<u64, Weak<Chart>>,
    /// In the order in which they joined the context: the first of several that fit equally gives the value of a variable.
    contexts: HashMap<Text, BTreeMap<u64, Weak<Chart>>>,
    joined: u64,
    /// The places of charts that were removed, by context and id: one that comes back gets its place again.
    left: IndexMap<(Text, Text), u64>,
}

/// So many places are kept. When there are more charts that were removed, the oldest would join as new ones.
const MOST_LEFT: usize = 10_000;

impl Charts {
    /// Whoever removes a chart sets its flag before telling: a change that is told late does not bring the chart back.
    fn add(&mut self, chart: &Arc<Chart>, shown: &shown::Chart) {
        if chart.flags().contains(ChartFlags::REMOVED) {
            return;
        }
        let known = self.by_number.entry(shown.number);
        known.or_insert_with(|| Arc::downgrade(chart));

        let context = chart.info().context.clone();
        let mut place = lock(&shown.place);
        if place.as_ref().is_some_and(|(known, _)| *known == context) {
            return;
        }
        if let Some((old, number)) = place.take() {
            self.leave(&old, number);
        }
        let before = self.left.shift_remove(&(context.clone(), chart.id.clone()));
        let number = before.unwrap_or_else(|| {
            self.joined += 1;
            self.joined
        });
        let of_context = self.contexts.entry(context.clone()).or_default();
        of_context.insert(number, Arc::downgrade(chart));
        *place = Some((context, number));
    }

    fn leave(&mut self, context: &Text, number: u64) {
        if let Some(charts) = self.contexts.get_mut(context) {
            charts.remove(&number);
            if charts.is_empty() {
                self.contexts.remove(context);
            }
        }
    }
}

impl HostHealth {
    pub(crate) fn new(node: Id) -> Self {
        Self {
            log: Arc::new(NodeLog::new(node)),
            ..Self::default()
        }
    }

    pub(crate) fn open(&self) {
        self.is_open.store(true, Ordering::Release);
    }

    pub(crate) fn is_open(&self) -> bool {
        self.is_open.load(Ordering::Acquire)
    }

    /// `None` if somebody has it.
    fn try_engine(&self) -> Option<MutexGuard<'_, Alarms>> {
        match self.engine.try_lock() {
            Ok(engine) => Some(engine),
            Err(TryLockError::Poisoned(engine)) => Some(engine.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    pub(crate) fn add_chart(&self, chart: &Arc<Chart>, shown: &shown::Chart) {
        lock(&self.charts).add(chart, shown);
    }

    /// The chart is not in its context any more. It keeps its number until its alerts have ended.
    pub(crate) fn chart_leaves(&self, chart: &Arc<Chart>, shown: &shown::Chart) {
        {
            let mut charts = lock(&self.charts);
            if let Some((context, number)) = lock(&shown.place).take() {
                charts.leave(&context, number);
                if charts.left.len() == MOST_LEFT {
                    charts.left.shift_remove_index(0);
                }
                charts.left.insert((context, chart.id.clone()), number);
            }
        }
        lock(&self.left).push(chart.clone());
    }

    pub(crate) fn chart(&self, id: ChartId) -> Option<Arc<Chart>> {
        lock(&self.charts).by_number.get(&id.0)?.upgrade()
    }

    pub(crate) fn charts_in(&self, context: &str) -> Vec<Arc<Chart>> {
        let charts = lock(&self.charts);
        let of_context = charts.contexts.get(context).into_iter().flatten();
        of_context
            .filter_map(|(_, chart)| chart.upgrade())
            .collect()
    }
}

/// A host that somebody keeps, with what health has of it.
#[derive(Clone, Copy)]
pub(crate) struct Pinned<'a> {
    pub(crate) health: &'a Health,
    pub(crate) host: &'a Arc<Host>,
    pub(crate) of: &'a HostHealth,
}

impl Health {
    pub(crate) fn of_host(&self, host: &Host) -> Arc<HostHealth> {
        let make = || Arc::new(HostHealth::new(host.machine_guid.into_bytes()));
        host.slots.get_or_init(SlotId::Health, make)
    }

    pub(crate) fn of_chart(&self, chart: &Arc<Chart>) -> Arc<shown::Chart> {
        let make = || {
            let number = self.next_chart.fetch_add(1, Ordering::Relaxed);
            Arc::new(shown::Chart::new(number, chart))
        };
        chart.slots.get_or_init(SlotId::Health, make)
    }

    pub(crate) fn with_node<T>(&self, host: &Arc<Host>, work: impl FnOnce(Pinned<'_>) -> T) -> T {
        let of = self.of_host(host);
        work(Pinned {
            health: self,
            host,
            of: &of,
        })
    }

    /// `work` gets `None` if the host with this id in the database is gone or about to go.
    pub(crate) fn with_pinned<T>(&self, id: &Id, work: impl FnOnce(Option<Pinned<'_>>) -> T) -> T {
        let hosts = self.hosts();
        let host = hosts.and_then(|hosts| hosts.by_guid(&uuid::Uuid::from_bytes(*id)));
        match host.as_ref().and_then(Host::pin) {
            Some(host) => self.with_node(&host, |node| work(Some(node))),
            None => work(None),
        }
    }
}

impl<'a> Pinned<'a> {
    pub(crate) fn id(self) -> &'a Id {
        &self.of.log.node
    }

    pub(crate) fn name(self) -> String {
        self.host.info().hostname.to_string()
    }

    /// Whether a pass that began goes on. To know whether queries can be answered takes too long to ask for each alert.
    pub(crate) fn may_go_on(self) -> bool {
        self.of.life.is_on() && self.host.is_online()
    }

    /// Whether it is evaluated.
    pub(crate) fn is_evaluated(self) -> bool {
        let health = self.health;
        let ingest = || self.host.status(health.clock(), health.started).ingest;
        self.may_go_on() && ingest() == IngestStatus::Online
    }

    pub(crate) fn with_engine<T>(self, work: impl FnOnce(&mut Alarms) -> T) -> T {
        let mut engine = lock(&self.of.engine);
        let left = self.end_alerts_of_left(&mut engine);
        let result = work(&mut engine);
        drop(engine);
        drop(left);
        // charts that left meanwhile
        self.end_left();
        result
    }

    /// Ends the alerts of the charts that have left, unless somebody has the engine: they do it then.
    pub(crate) fn end_left(self) {
        while !lock(&self.of.left).is_empty() {
            let Some(mut engine) = self.of.try_engine() else {
                return;
            };
            let left = self.end_alerts_of_left(&mut engine);
            drop(engine);
            drop(left);
        }
    }

    /// The caller drops the charts without the lock.
    fn end_alerts_of_left(self, engine: &mut Alarms) -> Vec<Arc<Chart>> {
        let left = std::mem::take(&mut *lock(&self.of.left));
        if left.is_empty() {
            return left;
        }
        let mut agent = Agent::new(self);
        for chart in &left {
            let number = self.health.of_chart(chart).number;
            engine.detach_chart(ChartId(number), &mut agent);
            lock(&self.of.charts).by_number.remove(&number);
        }
        left
    }

    /// All alerts are about to be made: with the labels of now, whatever was noted before.
    pub(crate) fn begin_labels(self) {
        let mut seen = lock(&self.of.labels);
        *seen = Some(Arc::clone(&self.host.labels()));
        self.of.life.forget(Changes::LABELS);
    }

    pub(crate) fn load_log(self, retention: u32) -> Result<(), Refused> {
        let undecided = self.of.log.load(self, retention)?;
        self.with_engine(|engine| {
            for entry in undecided {
                let event = &entry.event;
                let due = self.health.engine_time.of_stored(event.due);
                engine.restore(event.alert, event.number, due);
            }
        });
        Ok(())
    }

    /// Makes the alerts that a chart does not have yet, only those with this name if there is one.
    pub(crate) fn attach(self, chart: &Arc<Chart>, name: Option<&[u8]>) {
        // the rules may be replaced at any time: then the alerts of the new ones are missing
        while !self.attach_from(chart, name) {}
    }

    /// `false` if the rules were replaced meanwhile.
    fn attach_from(self, chart: &Arc<Chart>, name: Option<&[u8]>) -> bool {
        let shown = self.health.of_chart(chart);
        // the hook may tell of a new chart only after this
        self.of.add_chart(chart, &shown);
        let id = ChartId(shown.number);
        let mut agent = Agent::new(self);
        let set = self.health.rules();
        // Most rules fit no chart of most hosts: then nobody has to wait for the pass of the host.
        let matching = set.rules.matching(name, id, &agent);
        if matching.is_empty() {
            return true;
        }
        #[cfg(test)]
        self.health.probe.attach(self.health);
        let missing = self.with_engine(|engine| engine.missing(id, matching));
        for shared in missing {
            let Some(config) = set.configs.get(&shared.number) else {
                continue;
            };
            // not under the lock of the engine: this may wait for the disk
            let found = self.of.log.find(self.health, &who(&shared, &shown.id));
            let is_same_set = self.with_engine(|engine| {
                // Under the lock of the engine: who replaces the rules then takes this lock, to detach the alerts of the old ones.
                if !Arc::ptr_eq(&set, &self.health.rules()) {
                    return false;
                }
                if self.of.is_open() && self.of.life.is_on() {
                    agent.set_next(config.clone(), found);
                    engine.attach(id, &shared, &mut agent);
                } else {
                    // the host went meanwhile, and the caller may have taken the note that asked for this alert
                    self.note_new(chart);
                }
                true
            });
            if !is_same_set {
                return false;
            }
        }
        true
    }

    pub(crate) fn detach_chart(self, chart: &Arc<Chart>) {
        let id = ChartId(self.health.of_chart(chart).number);
        let mut agent = Agent::new(self);
        self.with_engine(|engine| engine.detach_chart(id, &mut agent));
    }

    pub(crate) fn detach_name(self, name: &[u8]) {
        self.of.cloud.call_off_snapshot();
        let mut agent = Agent::new(self);
        self.with_engine(|engine| engine.detach_name(name, &mut agent));
    }

    pub(crate) fn detach_all(self, is_closed: bool) {
        let of = self.of;
        of.cloud.call_off_snapshot();
        let mut agent = Agent::new(self);
        self.with_engine(|engine| {
            engine.detach_all(&mut agent);
            if is_closed {
                of.is_open.store(false, Ordering::Release);
                // a host that does not come back would keep their memory
                *engine = Engine::default();
                of.alerts.restart_version();
                of.log.clear();
            }
        });
    }

    /// Removes all alerts. When the host is back, they have to be made again: it sends its charts again then, but health hears of a
    /// chart only when something in it changed. Nobody takes these notes while the host is not collected.
    pub(crate) fn leave_all(self) {
        self.detach_all(false);
        for chart in self.host.charts() {
            self.note_new(&chart);
        }
    }

    pub(crate) fn note_new(self, chart: &Chart) {
        chart.set_flags(ChartFlags::PENDING_HEALTH_INITIALIZATION);
        self.of.life.note(Changes::CHART);
    }

    /// Whether a child is connected, or the daemon collects the host itself.
    pub(crate) fn is_collected(self) -> bool {
        self.host.is_online() || self.host.flags().contains(HostFlags::COLLECTOR_ONLINE)
    }

    pub(crate) fn explain(self, chart: &Arc<Chart>, name: &[u8]) -> Option<Explained> {
        let shown = self.health.of_chart(chart);
        self.of.add_chart(chart, &shown);
        let mut agent = Agent::new(self);
        let now = agent.clock();
        self.with_engine(|engine| engine.explain(ChartId(shown.number), name, now, &agent))
    }

    pub(crate) fn pass(self, now: i64, evaluator: &mut Evaluator) -> Option<i64> {
        let mut agent = Agent::in_pass(self, evaluator);
        self.of.log.save_refused(self);
        let evaluated = self.with_engine(|engine| self.evaluate(engine, now, &mut agent));
        agent.save();

        let pass = evaluated?;
        let mut letters = Letters::new(&agent);
        let is_told = pass.notify(&mut letters);
        letters.save_decided();
        if !is_told {
            self.with_engine(|engine| engine.keep(&pass));
        }
        pass.next
    }

    fn evaluate(self, engine: &mut Alarms, now: i64, agent: &mut Agent<'_>) -> Option<Pass> {
        engine.silencers = self.health.silencers.in_use();
        let pass = engine.run(now, agent)?;
        // Under the lock: otherwise the entry of an alert that goes meanwhile could be gone from the log.
        agent.keep(&pass.entries().collect::<Vec<u32>>());
        // before the messages: who gets one and looks has to find the alert
        self.of.life.show(Counts::of(engine));
        Some(pass)
    }

    /// Whether the alert is still there. As in C, it can go between this answer and the script.
    pub(crate) fn has(self, reminder: &Reminder) -> bool {
        self.with_engine(|engine| engine.has_reminded(reminder))
    }
}
