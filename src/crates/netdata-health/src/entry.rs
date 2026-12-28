// SPDX-License-Identifier: GPL-3.0-or-later
//! The engines of the hosts, and the rules that all of them share.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError};

use netdata_health_engine::answers::v1::Printed;
use netdata_health_engine::configuration::{Alert, Configuration, Identified};
use netdata_health_engine::definition::Definition;
use netdata_health_engine::engine::{Engine, Explained, Node, Pass, Reminder, Rules, Status};
use netdata_health_engine::pattern::Pattern;

use crate::cloud;
use crate::interface as c;
use crate::life::Life;
use crate::log::NodeLog;
use crate::node::{Agent, Letters, chart_id, name_of, terminated, who};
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
    /// For the queries. Each ends with a NUL.
    dimensions: Vec<u8>,
    time_group: Vec<u8>,
    comparison: Vec<u8>,
    condition: Vec<u8>,
}

impl Config {
    fn new(rule: &Arc<Identified>) -> Self {
        let lookup = &rule.definition.lookup;
        Self {
            rule: rule.clone(),
            printed: Printed::of(&rule.definition.rule),
            dimensions: terminated(&lookup.dimensions),
            time_group: terminated(lookup.group.name().as_bytes()),
            comparison: terminated(lookup.comparison.name().as_bytes()),
            condition: terminated(&lookup.condition),
        }
    }

    /// Valid as long as the value.
    pub(crate) fn lookup(&self) -> c::Lookup {
        let Definition { rule, lookup, .. } = &self.rule.definition;
        c::Lookup {
            dimensions: self.dimensions.as_ptr().cast(),
            time_group: self.time_group.as_ptr().cast(),
            condition: self.condition.as_ptr().cast(),
            comparison: self.comparison.as_ptr().cast(),
            operand: lookup.operand,
            after: rule.after,
            before: rule.before,
            options: lookup.options.0,
        }
    }
}

static RULES: LazyLock<Mutex<Arc<RuleSet>>> = LazyLock::new(Mutex::default);

/// No lock is ever poisoned: a panic stops the Agent.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn clock() -> i64 {
    // SAFETY: it has no conditions.
    unsafe { c::nd_health_clock() }
}

/// In microseconds: the time of day, and one that never goes back, and stands still while the computer sleeps.
#[must_use]
pub fn clocks() -> (u64, u64) {
    // SAFETY: they have no conditions.
    unsafe { (c::nd_health_clock_us(), c::nd_health_monotonic_us()) }
}

/// Nothing long may go on when the Agent ends.
pub(crate) fn is_running() -> bool {
    // SAFETY: it has no conditions.
    !unsafe { c::nd_health_agent_ends() }
}

pub(crate) fn log(severity: c::Severity, parts: &[&[u8]]) {
    let text = parts.concat();
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_health_log(c::Journal::Daemon, severity, c::Bytes::of(&text)) }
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
    left: Mutex<Vec<Left>>,
    /// The charts of the host may get alerts. It is set to false under the lock of the engine.
    is_open: AtomicBool,
    pub(crate) alerts: Alerts,
    pub(crate) log: Arc<NodeLog>,
    pub(crate) life: Life,
    pub(crate) cloud: cloud::Node,
}

/// A host that C keeps as long as the value, with what Rust has of it.
#[derive(Clone, Copy)]
pub struct Pinned<'a> {
    host: *mut c::RRDHOST,
    pub(crate) of: &'a Host,
}

impl<'a> Pinned<'a> {
    /// # Safety
    /// C keeps the host for `'a`, and `of` is what Rust has of it.
    pub(crate) unsafe fn new(host: *mut c::RRDHOST, of: &'a Host) -> Self {
        Self { host, of }
    }

    /// Valid as long as the value.
    pub(crate) fn host(self) -> *mut c::RRDHOST {
        self.host
    }

    /// In the database.
    pub(crate) fn id(self) -> &'a [u8; 16] {
        &self.of.log.node
    }

    #[must_use]
    pub fn name(self) -> Vec<u8> {
        // SAFETY: the host is valid.
        unsafe { name_of(self.host) }
    }

    /// Whether it is evaluated.
    pub(crate) fn is_online(self) -> bool {
        // SAFETY: the host is valid.
        unsafe { c::nd_health_is_online(self.host) }
    }

    /// Whether Cloud knows it.
    #[must_use]
    pub fn is_in_cloud(self) -> bool {
        // SAFETY: the host is valid.
        unsafe { c::nd_health_is_in_cloud(self.host) }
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

    #[must_use]
    pub fn state(self) -> c::NodeState {
        // SAFETY: the host is valid.
        unsafe { c::nd_health_node_state(self.host) }
    }
}

/// A host that C keeps until this is dropped, by the same thread.
pub(crate) struct Kept(c::Pinned);

impl Kept {
    pub(crate) fn node(&self) -> Pinned<'_> {
        // SAFETY: C keeps the host, and its engine with it.
        unsafe { Pinned::new(self.0.host, &(*self.0.engine).host) }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        // SAFETY: the host is from `nd_health_pin`, and nobody uses it after this.
        unsafe { c::nd_health_unpin(self.0.host) }
    }
}

pub(crate) enum Search {
    Found(Kept),
    /// There is one, but somebody tries to remove it.
    Busy,
    Nowhere,
}

/// The host with this id.
pub(crate) fn search(id: &[u8; 16], whose: c::IdOf) -> Search {
    let mut pinned = c::Pinned {
        host: std::ptr::null_mut(),
        engine: std::ptr::null(),
    };
    // SAFETY: the id and the place for the answer are valid for the call.
    match unsafe { c::nd_health_pin(id, whose, &mut pinned) } {
        c::Pin::Kept => Search::Found(Kept(pinned)),
        c::Pin::Busy => Search::Busy,
        c::Pin::Nowhere => Search::Nowhere,
    }
}

/// The host with this id in the database, unless it is gone or about to go.
pub(crate) fn pin(id: &[u8; 16]) -> Option<Kept> {
    match search(id, c::IdOf::Database) {
        Search::Found(host) => Some(host),
        Search::Busy | Search::Nowhere => None,
    }
}

struct Left {
    chart: *mut c::RRDSET,
    /// It keeps the chart.
    reference: *const c::DICTIONARY_ITEM,
}

// SAFETY: a chart may be used, and its reference given back, on any thread.
unsafe impl Send for Left {}

/// The engine uses each chart that has alerts by its address, at any time: such a chart is in the index of the host, or `left` has a
/// reference to it. Who takes a chart out of the index notes that before (`leave`), and then deletes the alerts (`end_left`), but
/// never waits for the engine: if somebody has it, they do that when they let go of it.
///
/// A chart is noted while it is still in the index, and whoever gets the engine ends the alerts of the noted ones first. So a new
/// chart with the same id gets its alerts after those of the old one have ended.
///
/// The unsafe functions need what the function of `interface` with the same name needs.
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

    /// Safety: the host is valid.
    pub(crate) unsafe fn with_engine<T>(
        &self,
        host: *mut c::RRDHOST,
        work: impl FnOnce(&mut Engine<Arc<Picture>>) -> T,
    ) -> T {
        // SAFETY: the caller promises it.
        unsafe {
            let mut engine = lock(&self.engine);
            let left = self.end_alerts_of_left(host, &mut engine);
            let result = work(&mut engine);
            drop(engine);
            give_back(host, left);
            // charts that left meanwhile
            self.end_left(host);
            result
        }
    }

    /// Ends the alerts of the charts that have left, unless somebody has the engine: they do it then.
    pub(crate) unsafe fn end_left(&self, host: *mut c::RRDHOST) {
        while !lock(&self.left).is_empty() {
            let Some(mut engine) = self.try_engine() else {
                return;
            };
            // SAFETY: the caller promises that the host is valid.
            unsafe {
                let left = self.end_alerts_of_left(host, &mut engine);
                drop(engine);
                give_back(host, left);
            }
        }
    }

    /// The engine may use the charts as long as it is locked: they are given back after that. Safety: the host is valid.
    unsafe fn end_alerts_of_left(
        &self,
        host: *mut c::RRDHOST,
        engine: &mut Engine<Arc<Picture>>,
    ) -> Vec<Left> {
        let left = std::mem::take(&mut *lock(&self.left));
        if !left.is_empty() {
            // SAFETY: the caller promises it.
            let mut agent = unsafe { Agent::new(host, self) };
            for left in &left {
                engine.detach_chart(chart_id(left.chart), &mut agent);
            }
        }
        left
    }

    /// `None` if somebody has it.
    fn try_engine(&self) -> Option<MutexGuard<'_, Engine<Arc<Picture>>>> {
        match self.engine.try_lock() {
            Ok(engine) => Some(engine),
            Err(TryLockError::Poisoned(engine)) => Some(engine.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    pub(crate) fn leave(&self, chart: *mut c::RRDSET, reference: *const c::DICTIONARY_ITEM) {
        lock(&self.left).push(Left { chart, reference });
    }

    pub(crate) unsafe fn load_log(&self, host: *mut c::RRDHOST, retention: u32) {
        // SAFETY: the caller promises that the host is valid.
        let undecided = unsafe { Agent::new(host, self) }.load_log(retention);
        let restore = |engine: &mut Engine<_>| {
            for entry in undecided {
                let event = &entry.event;
                engine.restore(event.alert, event.number, event.due);
            }
        };
        // SAFETY: the same.
        unsafe { self.with_engine(host, restore) }
    }

    pub(crate) unsafe fn attach(&self, host: *mut c::RRDHOST, chart: *mut c::RRDSET, name: &[u8]) {
        let name = (!name.is_empty()).then_some(name);
        // the rules may be replaced at any time: then the alerts of the new ones are missing
        // SAFETY: the caller promises that the host and the chart are valid.
        while !unsafe { self.attach_from(host, chart, name) } {}
    }

    /// `false` if the rules were replaced meanwhile. Safety: the host and the chart are valid.
    unsafe fn attach_from(
        &self,
        host: *mut c::RRDHOST,
        chart: *mut c::RRDSET,
        name: Option<&[u8]>,
    ) -> bool {
        let id = chart_id(chart);
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host, self) };
        let set = lock(&RULES).clone();
        // Most rules fit no chart of most hosts: then nobody has to wait for the pass of the host.
        let matching = set.rules.matching(name, id, &agent);
        if matching.is_empty() {
            return true;
        }
        // SAFETY: the same.
        let missing = unsafe { self.with_engine(host, |engine| engine.missing(id, matching)) };
        if missing.is_empty() {
            return true;
        }
        let texts = agent.chart(id);
        for shared in missing {
            let config = set.configs[&shared.number].clone();
            // not under the lock of the engine: this may wait for the disk
            let found = self.log.find(&who(&shared, &texts.id));
            let attach = |engine: &mut Engine<_>| {
                // Under the lock of the engine: who replaces the rules then takes this lock, to detach the alerts of the old ones.
                if !Arc::ptr_eq(&set, &lock(&RULES)) {
                    return false;
                }
                if self.is_open() && self.life.is_on() {
                    agent.set_next(config, found);
                    engine.attach(id, &shared, &mut agent);
                }
                true
            };
            // SAFETY: the same.
            if !unsafe { self.with_engine(host, attach) } {
                return false;
            }
        }
        true
    }

    pub(crate) unsafe fn detach_chart(&self, host: *mut c::RRDHOST, chart: *mut c::RRDSET) {
        // SAFETY: the caller promises that the host is valid.
        unsafe {
            let mut agent = Agent::new(host, self);
            self.with_engine(host, |engine| {
                engine.detach_chart(chart_id(chart), &mut agent);
            });
        }
    }

    pub(crate) unsafe fn detach_name(&self, host: *mut c::RRDHOST, name: &[u8]) {
        self.cloud.call_off_snapshot();
        // SAFETY: the caller promises that the host is valid.
        unsafe {
            let mut agent = Agent::new(host, self);
            self.with_engine(host, |engine| engine.detach_name(name, &mut agent));
        }
    }

    pub(crate) unsafe fn detach_all(&self, host: *mut c::RRDHOST, close: bool) {
        self.cloud.call_off_snapshot();
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host, self) };
        let detach = |engine: &mut Engine<_>| {
            engine.detach_all(&mut agent);
            if close {
                self.is_open.store(false, Ordering::Release);
                // a host that does not come back would keep their memory
                *engine = Engine::default();
                self.alerts.restart_version();
                self.log.clear();
            }
        };
        // SAFETY: the same.
        unsafe { self.with_engine(host, detach) }
    }

    pub(crate) unsafe fn explain(
        &self,
        host: *mut c::RRDHOST,
        chart: *mut c::RRDSET,
        name: &[u8],
    ) -> Option<Explained> {
        // SAFETY: the caller promises that the host is valid.
        unsafe {
            let mut agent = Agent::new(host, self);
            let now = agent.clock();
            self.with_engine(host, |engine| {
                engine.explain(chart_id(chart), name, now, &agent)
            })
        }
    }

    pub(crate) unsafe fn pass(
        &self,
        host: *mut c::RRDHOST,
        now: i64,
        scratch: *mut c_void,
    ) -> Option<i64> {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::in_pass(host, self, scratch) };
        self.log.save_refused(agent.node());
        // SAFETY: the same.
        let evaluated =
            unsafe { self.with_engine(host, |engine| self.evaluate(engine, now, &mut agent)) };
        agent.save();

        let pass = evaluated?;
        if !pass.notify(&mut Letters {
            agent: &agent,
            host: self,
        }) {
            // SAFETY: the same.
            unsafe { self.with_engine(host, |engine| engine.keep(&pass)) };
        }
        pass.next
    }

    fn evaluate(
        &self,
        engine: &mut Engine<Arc<Picture>>,
        now: i64,
        agent: &mut Agent,
    ) -> Option<Pass> {
        engine.silencers = silencers::in_use();
        let pass = engine.run(now, agent)?;
        // Under the lock: otherwise the entry of an alert that goes meanwhile could be gone from the log.
        agent.keep(&pass.entries().collect::<Vec<u32>>());
        // before the messages: who gets one and looks has to find the alert
        self.life.show(count(engine));
        Some(pass)
    }

    /// Whether the alert is still there. As in C, it can go between this answer and the script. Safety: the host is valid.
    pub(crate) unsafe fn has(&self, host: *mut c::RRDHOST, reminder: &Reminder) -> bool {
        // SAFETY: the caller promises it.
        unsafe { self.with_engine(host, |engine| engine.has_reminded(reminder)) }
    }
}

/// Safety: the host is valid, and nobody uses the charts by their address any more.
unsafe fn give_back(host: *mut c::RRDHOST, left: Vec<Left>) {
    for left in left {
        // SAFETY: the caller promises it.
        unsafe { c::nd_health_let_go_of_chart(host, left.reference) };
    }
}

/// The chart is freed after this.
///
/// # Safety
/// `shown` is what `nd_health_set_shown_chart` got.
pub(crate) unsafe fn forget_chart(shown: *const Chart) {
    // SAFETY: this is the count that `RRDSET.health` owns.
    let shown = unsafe { Arc::from_raw(shown) };
    assert!(
        !shown.has_alerts(),
        "a chart with alerts is freed: nobody said that it leaves the index"
    );
    shown.go();
}

fn count(engine: &Engine<Arc<Picture>>) -> c::Counts {
    let mut counts = c::Counts::default();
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
