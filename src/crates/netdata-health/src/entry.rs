// SPDX-License-Identifier: GPL-3.0-or-later
//! The engines of the hosts, and the rules that all of them share.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use netdata_health_engine::configuration::{Alert, Configuration, Identified};
use netdata_health_engine::engine::{Engine, Explained, Node, Pass, Reminder, Rules, Status};
use netdata_health_engine::pattern::Pattern;

use crate::interface as c;
use crate::log::NodeLog;
use crate::node::{Agent, Letters, chart_id, who};
use crate::shown::{Alerts, Chart, Picture};
use crate::silencers;

/// The rules in use, with what C needs of them.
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

/// A rule, and what C needs of it: the same for all its alerts.
pub(crate) struct Config {
    pub(crate) rule: Arc<Identified>,
    of_c: *mut c::RRD_ALERT_CONFIG,
}

impl Config {
    fn new(rule: &Arc<Identified>) -> Self {
        // SAFETY: the texts are valid for the call.
        let new = |definition: &_| unsafe { c::nd_health_config_new(definition) };
        Self {
            rule: rule.clone(),
            of_c: c::Definition::with(rule, new),
        }
    }

    /// Valid as long as the value.
    pub(crate) fn pointer(&self) -> *const c::RRD_ALERT_CONFIG {
        self.of_c
    }
}

// SAFETY: nobody changes it, and C frees it on any thread.
unsafe impl Send for Config {}
// SAFETY: as above.
unsafe impl Sync for Config {}

impl Drop for Config {
    fn drop(&mut self) {
        // SAFETY: it belongs to this value.
        unsafe { c::nd_health_config_free(self.of_c) }
    }
}

static RULES: LazyLock<Mutex<Arc<RuleSet>>> = LazyLock::new(Mutex::default);

/// No lock is ever poisoned: a panic stops the Agent.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Nothing long may go on when the Agent ends.
pub(crate) fn is_running() -> bool {
    // SAFETY: it has no conditions.
    !unsafe { c::nd_health_agent_ends() }
}

pub(crate) fn log(severity: c::Severity, parts: &[&[u8]]) {
    let text = parts.concat();
    // SAFETY: the text is valid for the call.
    unsafe { c::nd_health_log(severity, c::Bytes::of(&text)) }
}

/// Replaces the rules of all hosts. The alerts that exist stay: the caller then has C detach those of old rules and attach the
/// new ones, host by host. `allowed` are the names that `netdata.conf` allows.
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
    state: Mutex<State>,
    pub(crate) alerts: Alerts,
    pub(crate) log: Arc<NodeLog>,
}

#[derive(Default)]
struct State {
    engine: Engine<Arc<Picture>>,
    /// The charts of the host may get alerts.
    is_open: bool,
}

/// The unsafe functions need what the function of `interface` with the same name needs.
impl Host {
    pub(crate) fn new(log: NodeLog) -> Self {
        Self {
            log: Arc::new(log),
            ..Self::default()
        }
    }

    pub(crate) fn open(&self) {
        lock(&self.state).is_open = true;
    }

    pub(crate) fn is_open(&self) -> bool {
        lock(&self.state).is_open
    }

    pub(crate) unsafe fn load_log(&self, host: *mut c::RRDHOST, retention: u32) {
        // SAFETY: the caller promises that the host is valid.
        let undecided = unsafe { Agent::new(host, self) }.load_log(retention);
        let mut state = lock(&self.state);
        for entry in undecided {
            let event = &entry.event;
            state.engine.restore(event.alert, event.number, event.due);
        }
    }

    pub(crate) unsafe fn attach(&self, host: *mut c::RRDHOST, chart: *mut c::RRDSET, name: &[u8]) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host, self) };
        let name = (!name.is_empty()).then_some(name);
        // the rules may be replaced at any time: then the alerts of the new ones are missing
        while !self.attach_from(&mut agent, chart, name) {}
    }

    /// `false` if the rules were replaced meanwhile.
    fn attach_from(&self, agent: &mut Agent, chart: *mut c::RRDSET, name: Option<&[u8]>) -> bool {
        let id = chart_id(chart);
        let set = lock(&RULES).clone();
        // Most rules fit no chart of most hosts: then nobody has to wait for the pass of the host.
        let matching = set.rules.matching(name, id, agent);
        if matching.is_empty() {
            return true;
        }
        let missing = lock(&self.state).engine.missing(id, matching);
        if missing.is_empty() {
            return true;
        }
        let texts = agent.chart(id);
        for shared in missing {
            let config = set.configs[&shared.number].clone();
            let who = who(&shared, &texts.id);
            // not under the lock of the engine if it can be: this may wait for the disk, and who deletes a chart waits for us
            let found = agent.host_stays().then(|| self.log.find(&who));

            let mut state = lock(&self.state);
            if !state.is_open {
                break;
            }
            // Under the lock of the engine: who replaces the rules then takes this lock, to detach the alerts of the old ones.
            if !Arc::ptr_eq(&set, &lock(&RULES)) {
                return false;
            }
            let found = found.unwrap_or_else(|| self.log.find(&who));
            agent.set_next(config, found);
            state.engine.attach(id, &shared, agent);
        }
        true
    }

    pub(crate) unsafe fn detach_chart(&self, host: *mut c::RRDHOST, chart: *mut c::RRDSET) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host, self) };
        let mut state = lock(&self.state);
        state.engine.detach_chart(chart_id(chart), &mut agent);
    }

    /// The chart is freed after this.
    pub(crate) unsafe fn forget_chart(
        &self,
        host: *mut c::RRDHOST,
        chart: *mut c::RRDSET,
        shown: *const Chart,
    ) {
        // SAFETY: the caller promises that the host is valid.
        unsafe { self.detach_chart(host, chart) };
        if !shown.is_null() {
            // SAFETY: this is the count that `RRDSET.health` owns.
            unsafe { Arc::from_raw(shown) }.go();
        }
    }

    pub(crate) unsafe fn detach_name(&self, host: *mut c::RRDHOST, name: &[u8]) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host, self) };
        lock(&self.state).engine.detach_name(name, &mut agent);
    }

    pub(crate) unsafe fn detach_all(&self, host: *mut c::RRDHOST, close: bool) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host, self) };
        let mut state = lock(&self.state);
        state.engine.detach_all(&mut agent);
        if close {
            // with the events that wait; a host that does not come back would keep their memory
            *state = State::default();
            self.alerts.restart_version();
            self.log.clear();
        }
    }

    pub(crate) unsafe fn explain(
        &self,
        host: *mut c::RRDHOST,
        chart: *mut c::RRDSET,
        name: &[u8],
    ) -> Option<Explained> {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host, self) };
        let now = agent.clock();
        let state = lock(&self.state);
        state.engine.explain(chart_id(chart), name, now, &agent)
    }

    pub(crate) unsafe fn pass(
        &self,
        host: *mut c::RRDHOST,
        now: i64,
        scratch: *mut c_void,
    ) -> Option<i64> {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::in_pass(host, self, scratch) };
        // SAFETY: the same.
        unsafe { self.log.save_refused(host) };
        let evaluated = self.evaluate(now, &mut agent);
        agent.save();

        let pass = evaluated?;
        if !pass.notify(&mut Letters {
            agent: &agent,
            host: self,
        }) {
            lock(&self.state).engine.keep(&pass);
        }
        pass.next
    }

    /// Whether the alert is still there. As in C, it can go between this answer and the script.
    pub(crate) fn has(&self, reminder: &Reminder) -> bool {
        lock(&self.state).engine.has_reminded(reminder)
    }

    fn evaluate(&self, now: i64, agent: &mut Agent) -> Option<Pass> {
        let silencers = silencers::in_use();
        let mut state = lock(&self.state);
        state.engine.silencers = silencers;
        let pass = state.engine.run(now, agent)?;
        // Under the lock: otherwise the entry of an alert that goes meanwhile could be gone from the log.
        agent.keep(&pass.entries().collect::<Vec<u32>>());
        // before the messages: who gets one and looks has to find the alert
        agent.show_counts(&count(&state.engine));
        Some(pass)
    }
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
