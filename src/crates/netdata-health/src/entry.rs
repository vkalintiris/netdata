// SPDX-License-Identifier: GPL-3.0-or-later
//! The engines of the hosts, and the rules and silencers that all of them share.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use netdata_health_engine::engine::{Engine, Rules, Status};
use netdata_health_engine::expression::Expression;
use netdata_health_engine::pattern::Pattern;
use netdata_health_engine::rule::{Delay, Lookup, Repeat, Rule};
use netdata_health_engine::silencers::{Selector, Silence, Silencers};

use crate::interface as c;
use crate::node::{Agent, Letters, chart_id};

/// The rules in use, with the copies of the C prototypes that their alerts are made from.
#[derive(Default)]
struct RuleSet {
    rules: Rules,
    /// In the order in which C gave the rules.
    prototypes: Vec<Prototype>,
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

/// After a panic the value is what the panic left, which is still valid for Rust.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `operation`, whose panic must not unwind into C. A panic gives nothing.
fn contain<T>(operation: impl FnOnce() -> T) -> Option<T> {
    let mut payload = match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(value) => return Some(value),
        Err(payload) => payload,
    };
    // The drop of what a panic carries may panic again.
    while let Err(next) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        payload = next;
    }
    None
}

/// # Safety
/// As `netdata_health_set_rules`.
pub(crate) unsafe fn set_rules(rules: &[c::Rule], enabled_alerts: &[u8]) {
    contain(|| {
        let mut prototypes = Vec::with_capacity(rules.len());
        prototypes.extend(rules.iter().map(|rule| Prototype(rule.prototype)));
        // SAFETY: the caller promises that the texts are valid.
        let read = rules.iter().map(|rule| unsafe { (read(rule), rule.hash) });
        let rules = Rules::new(read, &Pattern::new(enabled_alerts));
        let new = Arc::new(RuleSet { rules, prototypes });
        let old = std::mem::replace(&mut *lock(&RULES), new);
        // not under the lock: it may free all of them
        drop(old);
    });
}

/// # Safety
/// The texts of the rule must be valid.
unsafe fn read(rule: &c::Rule) -> Rule {
    // SAFETY: the caller promises it.
    let text = |text: c::Bytes| unsafe { text.get() }.to_vec();
    let expression = |source: c::Bytes| Expression::parse(&text(source)).ok();
    Rule {
        name: text(rule.name),
        enabled: true,
        template: rule.is_template,
        on: text(rule.on),
        host_labels: text(rule.host_labels),
        chart_labels: text(rule.chart_labels),
        summary: text(rule.summary),
        info: text(rule.info),
        lookup: Lookup {
            after: rule.after,
            before: rule.before,
            ..Lookup::default()
        },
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
        ..Rule::default()
    }
}

/// # Safety
/// As `netdata_health_set_silencers`.
pub(crate) unsafe fn set_silencers(silence: c::Silence, all: bool, selectors: &[c::Selector]) {
    contain(|| {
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
    });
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
        contain(|| lock(&self.0).engine.restore(alert, entry, due));
    }

    pub(crate) unsafe fn attach(&self, host: *mut c::RRDHOST, chart: *mut c::RRDSET, name: &[u8]) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
        let name = (!name.is_empty()).then_some(name);
        // the rules may be replaced at any time: then the alerts of the new ones are missing
        contain(|| while !self.attach_from(&mut agent, chart, name) {});
    }

    /// `false` if the rules were replaced meanwhile.
    fn attach_from(&self, agent: &mut Agent, chart: *mut c::RRDSET, name: Option<&[u8]>) -> bool {
        let id = chart_id(chart);
        let set = lock(&RULES).clone();
        let missing = lock(&self.0).engine.missing(id, name, &set.rules, agent);
        for shared in missing {
            let prototype = set.prototypes[shared.number].0;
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
        contain(|| {
            let mut state = lock(&self.0);
            state.engine.detach_chart(chart_id(chart), &mut agent);
        });
    }

    pub(crate) unsafe fn detach_name(&self, host: *mut c::RRDHOST, name: &[u8]) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
        contain(|| lock(&self.0).engine.detach_name(name, &mut agent));
    }

    pub(crate) unsafe fn detach_all(&self, host: *mut c::RRDHOST, close: bool) {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::new(host) };
        contain(|| {
            let mut state = lock(&self.0);
            state.is_open &= !close;
            state.engine.detach_all(&mut agent);
        });
    }

    pub(crate) unsafe fn pass(
        &self,
        host: *mut c::RRDHOST,
        now: i64,
        scratch: *mut c_void,
    ) -> c::Outcome {
        // SAFETY: the caller promises that the host is valid.
        let mut agent = unsafe { Agent::in_pass(host, scratch) };
        let evaluated = contain(|| {
            let silencers = lock(&SILENCERS).clone();
            let mut state = lock(&self.0);
            state.engine.silencers = silencers;
            let pass = state.engine.run(now, &mut agent)?;
            // Under the lock: otherwise another thread could replace an entry, and free it, before it is kept.
            agent.keep(&pass.entries().collect::<Vec<u32>>());
            let mut outcome = count(&state.engine);
            outcome.next = pass.next.unwrap_or(0);
            Some((pass, outcome))
        });
        agent.save();

        let mut outcome = c::Outcome::default();
        if let Some((pass, evaluated)) = evaluated.flatten() {
            outcome = evaluated;
            contain(|| {
                if !pass.notify(&mut Letters(&agent)) {
                    lock(&self.0).engine.keep(&pass);
                }
            });
        }
        agent.end_pass();
        outcome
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
