// SPDX-License-Identifier: GPL-3.0-or-later
//! The engines of the hosts, and the rules that all of them share.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError};

use netdata_agent::{
    ChartRef, ChartReference, IdOf, Lookup, Scratch, clock as agent_clock,
    log::{self as agent_log, Journal, Priority},
    services,
};
use netdata_health_engine::answers::v1::Printed;
use netdata_health_engine::configuration::{Alert, Configuration, Identified};
use netdata_health_engine::definition::Definition;
use netdata_health_engine::engine::{Engine, Explained, Node, Pass, Reminder, Rules, Status};
use netdata_health_engine::pattern::Pattern;

use crate::cloud;
use crate::interface::Counts;
use crate::life::Life;
use crate::log::NodeLog;
use crate::node::{Agent, Letters, chart_id, who};
use crate::shown::{Alerts, Chart, Picture};
use crate::silencers;

/// The rules in use, with what was made of them.
#[derive(Clone, Default)]
struct RuleSet {
    rules: Rules,
    /// By the number of the rule.
    configs: HashMap<usize, Arc<Config>>,
    next_number: usize,
}

impl RuleSet {
    /// One that is switched off only gives its name a place.
    fn add(&mut self, rule: &Arc<Identified>, is_alert_on: bool) {
        let number = self.next_number;
        self.next_number += 1;
        if is_alert_on && rule.definition.rule.enabled {
            self.configs.insert(number, Arc::new(Config::new(rule)));
        }
        self.rules.add(number, rule, is_alert_on);
    }

    /// Takes out the rules of a name, which keeps its place among the others.
    fn take(&mut self, name: &[u8]) {
        for shared in self.rules.take(name) {
            self.configs.remove(&shared.number);
        }
    }

    fn put_in_use(self) {
        let old = std::mem::replace(&mut *lock(&RULES), Arc::new(self));
        // not under the lock: it may free all rules
        drop(old);
    }
}

/// A rule, and what was made of it for all its alerts.
pub(crate) struct Config {
    pub(crate) rule: Arc<Identified>,
    /// For the API.
    pub(crate) printed: Printed,
    /// For the queries.
    dimensions: CString,
    time_group: CString,
    condition: CString,
}

impl Config {
    fn new(rule: &Arc<Identified>) -> Self {
        let lookup = &rule.definition.lookup;
        Self {
            rule: rule.clone(),
            printed: Printed::of(&rule.definition.rule),
            dimensions: terminated(&lookup.dimensions),
            time_group: terminated(lookup.group.name().as_bytes()),
            condition: terminated(&lookup.condition_of_query()),
        }
    }

    pub(crate) fn lookup(&self) -> Lookup<'_> {
        let Definition { rule, lookup, .. } = &self.rule.definition;
        Lookup {
            dimensions: &self.dimensions,
            time_group: &self.time_group,
            condition: &self.condition,
            after: rule.after.into(),
            before: rule.before.into(),
            options: lookup.options.0,
        }
    }
}

static RULES: LazyLock<Mutex<Arc<RuleSet>>> = LazyLock::new(Mutex::default);

/// No lock is ever poisoned: a panic stops the Agent.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Up to the first NUL, as C reads it.
pub(crate) fn terminated(text: &[u8]) -> CString {
    let text = [text, b"\0"].concat();
    CStr::from_bytes_until_nul(&text).map_or_else(|_| CString::default(), CStr::to_owned)
}

/// The time of day in microseconds.
pub(crate) fn clock_us() -> u64 {
    agent_clock::time_of_day_us()
}

pub(crate) fn clock() -> i64 {
    (clock_us() / 1_000_000) as i64
}

/// In microseconds: the time of day, and one that never goes back, and stands still while the computer sleeps.
#[must_use]
pub fn clocks() -> (u64, u64) {
    (clock_us(), agent_clock::monotonic_us())
}

/// Nothing long may go on when the Agent ends.
pub(crate) fn is_running() -> bool {
    !services::agent_ends()
}

pub(crate) fn log(priority: Priority, parts: &[&[u8]]) {
    agent_log::line(Journal::Daemon, priority, &parts.concat());
}

/// Replaces the rules of all hosts. The alerts that exist stay: they are made anew after this, see `round`. `allowed` are the names that `netdata.conf` allows.
pub(crate) fn set_rules(allowed: Pattern, configuration: &Configuration) {
    let mut set = RuleSet {
        rules: Rules::new(allowed),
        ..RuleSet::default()
    };
    for (_, alert) in configuration.alerts() {
        for rule in alert.rules() {
            set.add(rule, alert.is_on);
        }
    }
    set.put_in_use();
}

/// The same for the rules of one name. Without an alert the name does not exist any more: if it gets rules again, it is the
/// last.
pub(crate) fn set_rules_of(name: &[u8], alert: Option<&Alert>) {
    let mut set = RuleSet::clone(&lock(&RULES).clone());
    set.take(name);
    match alert {
        Some(alert) => {
            for rule in alert.rules() {
                set.add(rule, alert.is_on);
            }
        }
        None => set.rules.forget(name),
    }
    set.put_in_use();
}

/// The engine of a host, its log, and what others see of its alerts.
#[derive(Default)]
pub(crate) struct Host {
    /// Only for `with_engine` and `end_left`.
    engine: Mutex<Engine<Arc<Picture>>>,
    /// Charts that leave the index of the host, or have left it, and may still have alerts.
    left: Mutex<Vec<ChartReference>>,
    /// The charts of the host may get alerts. It is set to false under the lock of the engine.
    is_open: AtomicBool,
    pub(crate) alerts: Alerts,
    pub(crate) log: Arc<NodeLog>,
    pub(crate) life: Life,
    pub(crate) cloud: cloud::Node,
}

/// The proof that Rust may use the Agent, see the rules of `interface`.
pub(crate) fn agent() -> netdata_agent::Agent {
    // SAFETY: C calls health only while the hosts are there, and holds none of the locks that this forbids.
    unsafe { netdata_agent::Agent::attach() }
}

/// A host that somebody keeps for `'a`, with what health has of it.
#[derive(Clone, Copy)]
pub struct Pinned<'a> {
    host: &'a netdata_agent::Host,
    pub(crate) of: &'a Host,
}

impl<'a> Pinned<'a> {
    /// The way for a host that C gives with its engine. Else it is [`of_host`](Self::of_host).
    ///
    /// # Safety
    /// `of` has only alerts of charts of this host.
    pub(crate) unsafe fn new(host: &'a netdata_agent::Host, of: &'a Host) -> Self {
        Self { host, of }
    }

    pub(crate) fn of_host(host: &'a netdata_agent::Host) -> Self {
        // SAFETY: a host that Rust finds was opened before, and keeps the pointer that it got then for as long as it is there.
        let of = unsafe { &*host.health().cast::<Host>() };
        Self { host, of }
    }

    #[must_use]
    pub fn host(self) -> &'a netdata_agent::Host {
        self.host
    }

    /// In the database.
    pub(crate) fn id(self) -> &'a [u8; 16] {
        &self.of.log.node
    }

    #[must_use]
    pub fn name(self) -> Vec<u8> {
        self.host.name().as_bytes().into()
    }

    /// Whether it is evaluated.
    pub(crate) fn is_evaluated(self) -> bool {
        self.is_on() && self.host.is_online()
    }

    /// Whether Cloud knows it.
    #[must_use]
    pub fn is_in_cloud(self) -> bool {
        self.host.is_in_cloud()
    }

    /// Whether alerts are not switched off for it.
    #[must_use]
    pub fn is_on(self) -> bool {
        self.of.life.is_on()
    }

    /// Before this time no alert is evaluated. 0 if there is no delay.
    #[must_use]
    pub fn postponed_until(self) -> i64 {
        self.of.life.postponed_until()
    }
}

/// The host with this id in the database, unless it is gone or about to go.
pub(crate) fn pin(id: &[u8; 16]) -> Option<netdata_agent::Host> {
    agent().host_with_id(id, IdOf::Database).ok()
}

/// The engine uses each chart that has alerts by its address, at any time: such a chart is in the index of the host, or `left` has a
/// reference to it. Who takes a chart out of the index notes that before (`leave`), and then deletes the alerts (`end_left`), but
/// never waits for the engine: if somebody has it, they do that when they let go of it.
///
/// A chart is noted while it is still in the index, and whoever gets the engine ends the alerts of the noted ones first. So a new
/// chart with the same id gets its alerts after those of the old one have ended.
impl Host {
    pub(crate) fn new(log: NodeLog) -> Self {
        Self {
            log: Arc::new(log),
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
    fn try_engine(&self) -> Option<MutexGuard<'_, Engine<Arc<Picture>>>> {
        match self.engine.try_lock() {
            Ok(engine) => Some(engine),
            Err(TryLockError::Poisoned(engine)) => Some(engine.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    pub(crate) fn leave(&self, chart: ChartReference) {
        lock(&self.left).push(chart);
    }
}

impl Pinned<'_> {
    pub(crate) fn with_engine<T>(self, work: impl FnOnce(&mut Engine<Arc<Picture>>) -> T) -> T {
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

    /// The engine may use the charts as long as it is locked: the caller gives them back after that.
    fn end_alerts_of_left(self, engine: &mut Engine<Arc<Picture>>) -> Vec<ChartReference> {
        let left = std::mem::take(&mut *lock(&self.of.left));
        if !left.is_empty() {
            let mut agent = Agent::new(self);
            for chart in &left {
                engine.detach_chart(chart_id(chart.chart()), &mut agent);
            }
        }
        left
    }

    pub(crate) fn load_log(self, retention: u32) {
        let undecided = Agent::new(self).load_log(retention);
        self.with_engine(|engine| {
            for entry in undecided {
                let event = &entry.event;
                engine.restore(event.alert, event.number, event.due);
            }
        });
    }

    /// Makes the alerts that a chart does not have yet, only those with this name if there is one.
    pub(crate) fn attach(self, chart: ChartRef<'_>, name: Option<&[u8]>) {
        // the rules may be replaced at any time: then the alerts of the new ones are missing
        while !self.attach_from(chart, name) {}
    }

    /// `false` if the rules were replaced meanwhile.
    fn attach_from(self, chart: ChartRef<'_>, name: Option<&[u8]>) -> bool {
        let id = chart_id(chart);
        let mut agent = Agent::new(self);
        let set = lock(&RULES).clone();
        // Most rules fit no chart of most hosts: then nobody has to wait for the pass of the host.
        let matching = set.rules.matching(name, id, &agent);
        if matching.is_empty() {
            return true;
        }
        let missing = self.with_engine(|engine| engine.missing(id, matching));
        if missing.is_empty() {
            return true;
        }
        let texts = agent.chart(id);
        for shared in missing {
            let config = set.configs[&shared.number].clone();
            // not under the lock of the engine: this may wait for the disk
            let found = self.of.log.find(&who(&shared, &texts.id));
            let is_same_set = self.with_engine(|engine| {
                // Under the lock of the engine: who replaces the rules then takes this lock, to detach the alerts of the old ones.
                if !Arc::ptr_eq(&set, &lock(&RULES)) {
                    return false;
                }
                if self.of.is_open() && self.is_on() {
                    agent.set_next(config, found);
                    engine.attach(id, &shared, &mut agent);
                }
                true
            });
            if !is_same_set {
                return false;
            }
        }
        true
    }

    pub(crate) fn detach_chart(self, chart: ChartRef<'_>) {
        let mut agent = Agent::new(self);
        self.with_engine(|engine| engine.detach_chart(chart_id(chart), &mut agent));
    }

    pub(crate) fn detach_name(self, name: &[u8]) {
        self.of.cloud.call_off_snapshot();
        let mut agent = Agent::new(self);
        self.with_engine(|engine| engine.detach_name(name, &mut agent));
    }

    pub(crate) fn detach_all(self, close: bool) {
        let of = self.of;
        of.cloud.call_off_snapshot();
        let mut agent = Agent::new(self);
        self.with_engine(|engine| {
            engine.detach_all(&mut agent);
            if close {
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
            chart.get().note_new();
        }
    }

    pub(crate) fn explain(self, chart: ChartRef<'_>, name: &[u8]) -> Option<Explained> {
        let mut agent = Agent::new(self);
        let now = agent.clock();
        self.with_engine(|engine| engine.explain(chart_id(chart), name, now, &agent))
    }

    pub(crate) fn pass(self, now: i64, scratch: &mut Scratch) -> Option<i64> {
        let mut agent = Agent::in_pass(self, scratch);
        self.of.log.save_refused(self);
        let evaluated = self.with_engine(|engine| self.evaluate(engine, now, &mut agent));
        agent.save();

        let pass = evaluated?;
        if !pass.notify(&mut Letters { agent: &agent }) {
            self.with_engine(|engine| engine.keep(&pass));
        }
        pass.next
    }

    fn evaluate(
        self,
        engine: &mut Engine<Arc<Picture>>,
        now: i64,
        agent: &mut Agent,
    ) -> Option<Pass> {
        engine.silencers = silencers::in_use();
        let pass = engine.run(now, agent)?;
        // Under the lock: otherwise the entry of an alert that goes meanwhile could be gone from the log.
        agent.keep(&pass.entries().collect::<Vec<u32>>());
        // before the messages: who gets one and looks has to find the alert
        self.of.life.show(count(engine));
        Some(pass)
    }

    /// Whether the alert is still there. As in C, it can go between this answer and the script.
    pub(crate) fn has(self, reminder: &Reminder) -> bool {
        self.with_engine(|engine| engine.has_reminded(reminder))
    }
}

/// The chart is freed after this.
///
/// # Safety
/// `shown` is what `ChartRef::set_health` got.
pub(crate) unsafe fn forget_chart(chart: ChartRef<'_>) {
    let shown = chart.health().cast::<Chart>();
    if shown.is_null() {
        return;
    }
    // SAFETY: nobody else uses the chart, so nobody gives it another one. This is the count that the chart owns.
    let shown = unsafe {
        chart.set_health(std::ptr::null());
        Arc::from_raw(shown)
    };
    assert!(
        !shown.has_alerts(),
        "a chart with alerts is freed: nobody said that it leaves the index"
    );
    shown.go();
}

fn count(engine: &Engine<Arc<Picture>>) -> Counts {
    let mut counts = Counts::default();
    for alert in engine.alerts() {
        match alert.status {
            Status::Removed => {}
            Status::Undefined => counts.undefined += 1,
            Status::Uninitialized => counts.uninitialized += 1,
            Status::Clear => counts.clear += 1,
            Status::Warning => counts.warning += 1,
            Status::Critical => counts.critical += 1,
        }
    }
    counts
}
