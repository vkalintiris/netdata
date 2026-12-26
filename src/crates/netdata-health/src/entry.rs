// SPDX-License-Identifier: GPL-3.0-or-later
//! The engines of the hosts, and the rules and silencers that all of them share.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use netdata_health_engine::engine::{Engine, Explained, Node, Pass, Reminder, Rules, Status};
use netdata_health_engine::expression::Expression;
use netdata_health_engine::pattern::Pattern;
use netdata_health_engine::rule::{Delay, Repeat, Rule};
use netdata_health_engine::silencers::{Selector, Silence, Silencers};

use crate::interface as c;
use crate::node::{Agent, Letters, chart_id};

/// The rules in use, with the copies of the C prototypes that their alerts are made from.
#[derive(Clone, Default)]
struct RuleSet {
    rules: Rules,
    /// By the number of the rule.
    prototypes: HashMap<usize, Arc<Prototype>>,
    next_number: usize,
}

impl RuleSet {
    /// # Safety
    /// The texts of the rule must be valid.
    unsafe fn add(&mut self, rule: &c::Rule) {
        let number = self.next_number;
        self.next_number += 1;
        if !rule.prototype.is_null() {
            let prototype = Arc::new(Prototype(rule.prototype));
            self.prototypes.insert(number, prototype);
        }
        // SAFETY: the caller promises it.
        self.rules.add(number, unsafe { read(rule) });
    }

    /// Takes out the rules of a name, which keeps its place among the others.
    fn take(&mut self, name: &[u8]) {
        for shared in self.rules.take(name) {
            self.prototypes.remove(&shared.number);
        }
    }

    fn put_in_use(self) {
        let old = std::mem::replace(&mut *lock(&RULES), Arc::new(self));
        // not under the lock: it may free all rules
        drop(old);
    }
}

struct Prototype(*mut c::RRD_ALERT_PROTOTYPE);

// SAFETY: nobody changes the copy, and C frees it on any thread.
unsafe impl Send for Prototype {}
// SAFETY: as above.
unsafe impl Sync for Prototype {}

impl Drop for Prototype {
    fn drop(&mut self) {
        // SAFETY: the copy belongs to this value.
        unsafe { c::nd_health_prototype_free(self.0) }
    }
}

static RULES: LazyLock<Mutex<Arc<RuleSet>>> = LazyLock::new(Mutex::default);
static SILENCERS: LazyLock<Mutex<Arc<Silencers>>> = LazyLock::new(Mutex::default);

/// No lock is ever poisoned: a panic stops the Agent.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// # Safety
/// As `netdata_health_set_rules`.
pub(crate) unsafe fn set_rules(rules: &[c::Rule], enabled_alerts: &[u8]) {
    let mut set = RuleSet {
        rules: Rules::new(Pattern::new(enabled_alerts)),
        ..RuleSet::default()
    };
    for rule in rules {
        // SAFETY: the caller promises that the texts are valid.
        unsafe { set.add(rule) };
    }
    set.put_in_use();
}

/// # Safety
/// As `netdata_health_set_rules_of`.
pub(crate) unsafe fn set_rules_of(name: &[u8], rules: &[c::Rule]) {
    let mut set = RuleSet::clone(&lock(&RULES).clone());
    set.take(name);
    if rules.is_empty() {
        set.rules.forget(name);
    }
    for rule in rules {
        // SAFETY: the caller promises that the texts are valid.
        unsafe { set.add(rule) };
    }
    set.put_in_use();
}

/// # Safety
/// The texts of the rule must be valid.
unsafe fn read(rule: &c::Rule) -> Rule {
    // SAFETY: the caller promises it.
    let text = |text: c::Bytes| unsafe { text.get() }.to_vec();
    let expression = |source: c::Bytes| Expression::parse(&text(source)).ok();
    Rule {
        name: text(rule.name),
        enabled: !rule.prototype.is_null(),
        template: rule.is_template,
        on: text(rule.on),
        host_labels: text(rule.host_labels),
        chart_labels: text(rule.chart_labels),
        summary: text(rule.summary),
        info: text(rule.info),
        after: rule.after,
        before: rule.before,
        calculation: expression(rule.calculation),
        warning: expression(rule.warning),
        critical: expression(rule.critical),
        every: rule.every,
        no_clear_notification: rule.no_clear_notification,
        delay: Delay {
            up: rule.delay_up,
            down: rule.delay_down,
            max: rule.delay_max,
            multiplier: rule.delay_multiplier,
        },
        repeat: Repeat {
            warning: rule.repeat_warning,
            critical: rule.repeat_critical,
        },
    }
}

/// # Safety
/// As `netdata_health_set_silencers`.
pub(crate) unsafe fn set_silencers(silence: c::Silence, all: bool, selectors: &[c::Selector]) {
    let pattern = |text: c::Bytes| {
        if text.data.is_null() {
            Pattern::default()
        } else {
            // SAFETY: the caller promises that the texts are valid.
            Pattern::new(unsafe { text.get() })
        }
    };
    let selector = |selector: &c::Selector| Selector {
        alerts: pattern(selector.alerts),
        charts: pattern(selector.charts),
        contexts: pattern(selector.contexts),
        hosts: pattern(selector.hosts),
    };
    let silencers = Silencers {
        all,
        kind: match silence {
            c::Silence::None => Silence::None,
            c::Silence::Notifications => Silence::Notifications,
            c::Silence::Alerts => Silence::Alerts,
        },
        selectors: selectors.iter().map(selector).collect(),
    };
    *lock(&SILENCERS) = Arc::new(silencers);
}

/// The engine of a host.
#[derive(Default)]
pub(crate) struct Host(Mutex<State>);

#[derive(Default)]
struct State {
    engine: Engine,
    /// The charts of the host may get alerts.
    is_open: bool,
}

/// The unsafe functions need what the function of `interface` with the same name needs.
impl Host {
    pub(crate) fn open(&self) {
        lock(&self.0).is_open = true;
    }

    pub(crate) fn restore(&self, alert: u32, entry: u32, due: i64) {
        lock(&self.0).engine.restore(alert, entry, due);
    }

    pub(crate) unsafe fn attach(&self, host: *mut c::RRDHOST, chart: *mut c::RRDSET, name: &[u8]) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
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
        let missing = lock(&self.0).engine.missing(id, matching);
        for shared in missing {
            let prototype = set.prototypes[&shared.number].0;
            // not under the lock of the engine if it can be: this may wait for the disk, and who deletes a chart waits for us
            let known = agent.host_stays().then(|| agent.find(chart, prototype));

            let mut state = lock(&self.0);
            if !state.is_open {
                break;
            }
            // Under the lock of the engine: who replaces the rules then takes this lock, to detach the alerts of the old ones.
            if !Arc::ptr_eq(&set, &lock(&RULES)) {
                return false;
            }
            let known = known.unwrap_or_else(|| agent.find(chart, prototype));
            agent.set_next(prototype, known);
            state.engine.attach(id, &shared, agent);
        }
        true
    }

    pub(crate) unsafe fn detach_chart(&self, host: *mut c::RRDHOST, chart: *mut c::RRDSET) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
        let mut state = lock(&self.0);
        state.engine.detach_chart(chart_id(chart), &mut agent);
    }

    pub(crate) unsafe fn detach_name(&self, host: *mut c::RRDHOST, name: &[u8]) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
        lock(&self.0).engine.detach_name(name, &mut agent);
    }

    pub(crate) unsafe fn detach_all(&self, host: *mut c::RRDHOST, close: bool) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
        let mut state = lock(&self.0);
        state.engine.detach_all(&mut agent);
        if close {
            // its log goes too, with the events that wait; a host that does not come back would keep their memory
            *state = State::default();
        }
    }

    pub(crate) unsafe fn explain(
        &self,
        host: *mut c::RRDHOST,
        chart: *mut c::RRDSET,
        name: &[u8],
    ) -> Option<Explained> {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
        let now = agent.clock();
        let state = lock(&self.0);
        state.engine.explain(chart_id(chart), name, now, &agent)
    }

    pub(crate) unsafe fn pass(
        &self,
        host: *mut c::RRDHOST,
        now: i64,
        scratch: *mut c_void,
    ) -> c::Outcome {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::in_pass(host, scratch) };
        let evaluated = self.evaluate(now, &mut agent);
        agent.save();

        let mut outcome = c::Outcome::default();
        if let Some((pass, evaluated)) = evaluated {
            outcome = evaluated;
            if !pass.notify(&mut Letters {
                agent: &agent,
                host: self,
            }) {
                lock(&self.0).engine.keep(&pass);
            }
        }
        agent.end_pass();
        outcome
    }

    /// Whether the alert is still there. As in C, it can go between this answer and the script.
    pub(crate) fn has(&self, reminder: &Reminder) -> bool {
        lock(&self.0).engine.has_reminded(reminder)
    }

    fn evaluate(&self, now: i64, agent: &mut Agent) -> Option<(Pass, c::Outcome)> {
        let silencers = lock(&SILENCERS).clone();
        let mut state = lock(&self.0);
        state.engine.silencers = silencers;
        let pass = state.engine.run(now, agent)?;
        // Under the lock: otherwise another thread could replace an entry, and free it, before it is kept.
        agent.keep(&pass.entries().collect::<Vec<u32>>());
        let mut outcome = count(&state.engine);
        outcome.next = pass.next.unwrap_or(0);
        Some((pass, outcome))
    }
}

fn count(engine: &Engine) -> c::Outcome {
    let mut outcome = c::Outcome {
        is_complete: true,
        ..c::Outcome::default()
    };
    for alert in engine.alerts() {
        match alert.status {
            Status::Removed => {}
            Status::Undefined => outcome.undefined += 1,
            Status::Uninitialized => outcome.uninitialized += 1,
            Status::Clear => outcome.clear += 1,
            Status::Warning => outcome.warning += 1,
            Status::Critical => outcome.critical += 1,
        }
    }
    outcome
}
