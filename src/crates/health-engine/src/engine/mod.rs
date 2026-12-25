// SPDX-License-Identifier: GPL-3.0-or-later
//! Attaches rules to the charts of a node, evaluates them when they are due, and decides what to notify, as the C code in
//! `health_event_loop.c`, `rrdcalc.c` and `health_notifications.c` does.

mod alert;
mod node;
mod notifications;
mod rules;
mod variables;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub use alert::{Alert, Flags};
pub use node::{
    Answer, Change, Chart, ChartId, Collection, Event, Known, Message, Node, Others, Part, Reading,
    Resolved, Status, Unsent,
};
pub use rules::Rules;

use crate::expression::{Error, Workspace};
use crate::pattern::Label;
use crate::silencers::{Silence, Silencers};
use notifications::{Transition, Waiting};

/// Seconds that an alert stays when its chart is not collected any more.
const OBSOLETE_AFTER: i64 = 60;

/// The alerts of one node.
#[derive(Debug, Default)]
pub struct Engine {
    pub host: Vec<u8>,
    pub labels: Vec<Label>,
    pub silencers: Arc<Silencers>,
    /// Seconds without evaluations after the machine was suspended.
    pause: i64,
    paused_until: i64,

    rules: Arc<Rules>,
    /// In the order in which they were made: an alert that uses another one sees its value of this pass if the other
    /// one is older. A deleted alert leaves a hole.
    alerts: Vec<Option<Alert>>,
    holes: usize,
    of_chart: HashMap<ChartId, Vec<usize>>,
    of_name: HashMap<Arc<[u8]>, BTreeSet<usize>>,
    /// By the number of the alert: a new event takes the place of one that waits.
    waiting: HashMap<u32, Waiting>,
    /// How many events there were: they are decided from the last to the first.
    events: u64,
    workspace: Workspace,
}

impl Engine {
    pub fn new(pause: i64) -> Self {
        Self {
            pause,
            ..Self::default()
        }
    }

    pub fn alerts(&self) -> impl Iterator<Item = &Alert> {
        self.alerts.iter().flatten()
    }

    /// An entry of the log from before a restart that no notification was decided for. The oldest comes first.
    pub fn restore(&mut self, alert: u32, entry: u32, due: i64) {
        self.wait(alert, Waiting::removed(entry, due));
    }

    /// Makes all alerts again.
    pub fn set_rules(&mut self, rules: Arc<Rules>, node: &mut impl Node) {
        self.detach_all(node);
        self.rules = rules;
        for chart in node.charts() {
            self.attach(chart, None, node);
        }
    }

    /// The rules of one name changed: only their alerts are made again. `rules` are all rules.
    pub fn set_rules_of(&mut self, name: &[u8], rules: Arc<Rules>, node: &mut impl Node) {
        for place in self.of_name.remove(name).unwrap_or_default() {
            if let Some(alert) = self.delete(place, node)
                && let Some(places) = self.of_chart.get_mut(&alert.chart)
            {
                places.retain(|other| *other != place);
            }
        }
        self.fill_holes();
        self.rules = rules;
        for chart in node.charts() {
            self.attach(chart, Some(name), node);
        }
    }

    /// The node is not collected any more. If it returns, all its charts are [`Change::New`].
    pub fn detach_all(&mut self, node: &mut impl Node) {
        for place in 0..self.alerts.len() {
            self.delete(place, node);
        }
        self.alerts.clear();
        self.holes = 0;
        self.of_chart.clear();
        self.of_name.clear();
    }

    /// The chart does not exist any more: the node is not asked for it again.
    pub fn detach_chart(&mut self, chart: ChartId, node: &mut impl Node) {
        for place in self.of_chart.remove(&chart).unwrap_or_default() {
            if let Some(alert) = self.delete(place, node)
                && let Some(places) = self.of_name.get_mut(&alert.shared.name)
            {
                places.remove(&place);
            }
        }
        self.fill_holes();
    }

    /// One pass over the alerts. Gives the time at which the next one is due.
    pub fn run(&mut self, now: i64, resumed: bool, node: &mut impl Node) -> Option<i64> {
        for (chart, change) in node.changed_charts() {
            if change == Change::Labels {
                self.detach_chart(chart, node);
            }
            self.attach(chart, None, node);
        }

        if resumed {
            self.paused_until = now.saturating_add(self.pause);
        }
        if now < self.paused_until {
            return None;
        }
        // a clock that is set back does not bring the pause back
        self.paused_until = 0;

        let mut next = None;
        let mut any = false;
        for place in 0..self.alerts.len() {
            any |= self.compute_value(place, now, &mut next, node);
        }
        if any {
            for place in 0..self.alerts.len() {
                self.decide_status(place, now, &mut next, node);
            }
        }
        self.notify(now, any, node);
        next
    }

    fn attach(&mut self, id: ChartId, name: Option<&[u8]>, node: &mut impl Node) {
        let chart = node.chart(id);
        for shared in self
            .rules
            .matching(name, &chart, &self.labels, || node.labels(id))
        {
            let of_chart = self.of_chart.get(&id).into_iter().flatten();
            let mut names = of_chart.flat_map(|place| &self.alerts[*place]);
            if names.any(|alert| alert.shared.name == shared.name) {
                continue;
            }

            let now = node.clock();
            let mut alert = Alert::new(shared.clone(), id, now);
            alert.labels_version = node.collection(id).labels_version;
            alert.fill_texts(&node.chart(id), || node.labels(id));
            let known = node.known(&shared.name, id, &shared.hash);
            alert.id = known.alert;
            alert.next_event = known.next_event;

            let place = self.alerts.len();
            self.alerts.push(Some(alert));
            self.of_chart.entry(id).or_default().push(place);
            self.of_name
                .entry(shared.name.clone())
                .or_default()
                .insert(place);
            let made = Transition {
                old: Status::Removed,
                new: Status::Uninitialized,
                old_value: f64::NAN,
                value: f64::NAN,
                time: now,
                delay: 0,
            };
            self.change(place, &made, node);
        }
    }

    /// The indexes are left to the caller.
    fn delete(&mut self, place: usize, node: &mut impl Node) -> Option<Alert> {
        let alert = self.alerts[place].as_ref()?;
        if alert.status != Status::Removed {
            let deleted = Transition {
                old: alert.status,
                new: Status::Removed,
                old_value: alert.old_value,
                value: alert.value,
                time: node.clock(),
                delay: 0,
            };
            self.change(place, &deleted, node);
        }
        self.holes += 1;
        self.alerts[place].take()
    }

    /// Once most places are empty.
    fn fill_holes(&mut self) {
        if self.holes <= self.alerts.len() / 2 {
            return;
        }
        self.alerts.retain(Option::is_some);
        self.holes = 0;
        self.of_chart.clear();
        self.of_name.clear();
        for (place, alert) in self.alerts.iter().enumerate() {
            let alert = alert.as_ref().expect("no hole is left");
            self.of_chart.entry(alert.chart).or_default().push(place);
            self.of_name
                .entry(alert.shared.name.clone())
                .or_default()
                .insert(place);
        }
    }

    /// The first half of an evaluation: the query and the calculation. `false` if the alert is not due.
    fn compute_value(
        &mut self,
        place: usize,
        now: i64,
        next: &mut Option<i64>,
        node: &mut impl Node,
    ) -> bool {
        let Some(alert) = &mut self.alerts[place] else {
            return false;
        };
        let collection = node.collection(alert.chart);
        if alert.labels_version != collection.labels_version {
            alert.labels_version = collection.labels_version;
            let chart = alert.chart;
            alert.fill_texts(&node.chart(chart), || node.labels(chart));
        }

        let silence = if self.silencers.are_set() {
            let chart = node.chart(alert.chart);
            self.silencers
                .silence(&alert.shared.name, chart.id, chart.context, &self.host)
        } else {
            Silence::None
        };
        alert.flags.set(Flags::DISABLED, silence == Silence::Alerts);
        alert
            .flags
            .set(Flags::SILENCED, silence == Silence::Notifications);
        if silence == Silence::Alerts {
            return false;
        }

        if collection.obsolete
            && alert.status != Status::Removed
            && !alert.is_repeating()
            && collection.last.saturating_add(OBSOLETE_AFTER) < now
        {
            self.remove(place, node);
        }

        let alert = self.alerts[place].as_mut().expect("it is there");
        let is_due = is_due(alert, &collection, now, next, node);
        alert.flags.set(Flags::RUNNABLE, is_due);
        if !is_due {
            return false;
        }

        alert.old_value = alert.value;
        if alert.rule().lookup.after != 0 {
            let answer = node.query(alert.id, alert.chart, &alert.shared.rule);
            alert.flags.set(Flags::QUERY_FAILED, answer.value.is_none());
            alert.flags.set(Flags::QUERY_EMPTY, answer.empty);
            alert.value = answer.value.filter(|_| !answer.empty).unwrap_or(f64::NAN);
            alert.after = answer.after;
            alert.before = answer.before;
        }
        if let Some(result) = self.evaluate(place, Part::Calculation, node) {
            let alert = self.alerts[place].as_mut().expect("it is there");
            alert.value = result.unwrap_or(f64::NAN);
        }
        true
    }

    /// The chart is not collected any more.
    fn remove(&mut self, place: usize, node: &mut impl Node) {
        let alert = self.alerts[place].as_ref().expect("it is there");
        let removed = Transition {
            old: alert.status,
            new: Status::Removed,
            old_value: alert.value,
            value: f64::NAN,
            time: node.clock(),
            delay: 0,
        };
        self.change(place, &removed, node);

        let alert = self.alerts[place].as_mut().expect("it is there");
        alert.old_status = removed.old;
        alert.status = Status::Removed;
        alert.changed = removed.time;
        alert.changed_value = removed.old_value;
        alert.updated = removed.time;
        alert.value = f64::NAN;
    }

    /// The second half: `warn` and `crit`, which see the new values of all alerts.
    fn decide_status(
        &mut self,
        place: usize,
        now: i64,
        next: &mut Option<i64>,
        node: &mut impl Node,
    ) {
        let Some(alert) = &self.alerts[place] else {
            return;
        };
        if !alert.flags.has(Flags::RUNNABLE) || alert.flags.has(Flags::DISABLED) {
            return;
        }

        let is_raised = |result: Option<Result<f64, _>>| match result {
            Some(Ok(number)) if number.is_finite() => Some(number != 0.0),
            _ => None,
        };
        let warning = is_raised(self.evaluate(place, Part::Warning, node));
        let critical = is_raised(self.evaluate(place, Part::Critical, node));
        let status = match (warning, critical) {
            (_, Some(true)) => Status::Critical,
            (Some(true), _) => Status::Warning,
            (None, None) => Status::Undefined,
            _ => Status::Clear,
        };

        let alert = self.alerts[place].as_mut().expect("it is there");
        let old = alert.status;
        if status != old {
            let delay = alert.shared.rule.delay;
            if now > alert.delay_until {
                alert.delay_up = delay.up;
                alert.delay_down = delay.down;
            } else {
                alert.delay_up = delay.after_change(alert.delay_up);
                alert.delay_down = delay.after_change(alert.delay_down);
            }
            alert.last_delay = if status > old {
                alert.delay_up
            } else {
                alert.delay_down
            };
            alert.delay_until = now.saturating_add(alert.last_delay.into());
            let decided = Transition {
                old,
                new: status,
                old_value: alert.old_value,
                value: alert.value,
                time: now,
                delay: alert.last_delay,
            };
            self.change(place, &decided, node);

            let alert = self.alerts[place].as_mut().expect("it is there");
            alert.changed_value = alert.value;
            alert.changed = now;
            alert.old_status = old;
            alert.status = status;
            if alert.is_repeating() {
                alert.last_repeat = now;
                if status == Status::Clear {
                    alert.flags.set(Flags::REPEATED, true);
                }
            }
        }

        let alert = self.alerts[place].as_mut().expect("it is there");
        alert.updated = now;
        alert.next = now.saturating_add(alert.rule().every.into());
        earliest(next, alert.next);
    }

    /// `None` if the rule has no such expression.
    fn evaluate(
        &mut self,
        place: usize,
        part: Part,
        node: &mut impl Node,
    ) -> Option<Result<f64, Error>> {
        let mut workspace = std::mem::take(&mut self.workspace);
        let alert = self.alerts[place].as_ref().expect("it is there");
        let rule = &alert.shared.rule;
        let (expression, flag) = match part {
            Part::Calculation => (&rule.calculation, Flags::CALCULATION_ERROR),
            Part::Warning => (&rule.warning, Flags::WARNING_ERROR),
            Part::Critical => (&rule.critical, Flags::CRITICAL_ERROR),
        };

        let result = expression.as_ref().map(|expression| {
            let now = node.clock();
            let result = expression.evaluate(&mut workspace, |name| {
                let resolved = self.resolve(alert, name, now, node);
                node.resolved(alert.id, name, resolved);
                resolved.map(|resolved| resolved.value)
            });
            node.evaluated(alert.id, part, result, workspace.log());
            result
        });

        if let Some(result) = result {
            let alert = self.alerts[place].as_mut().expect("it is there");
            alert.flags.set(flag, result.is_err());
            if let Some(log) = alert.log_mut(part)
                && **log != *workspace.log()
            {
                *log = workspace.log().into();
            }
        }
        self.workspace = workspace;
        result
    }
}

fn earliest(next: &mut Option<i64>, time: i64) {
    *next = Some(next.map_or(time, |next| next.min(time)));
}

fn is_due(
    alert: &Alert,
    collection: &Collection,
    now: i64,
    next: &mut Option<i64>,
    node: &impl Node,
) -> bool {
    if alert.next > now {
        earliest(next, alert.next);
        return false;
    }
    if collection.obsolete || collection.last == 0 || collection.samples < 2 {
        return false;
    }

    let every = i64::from(collection.every);
    let (first, last) = node.stored(alert.chart);
    if now + every < first {
        return false;
    }
    let lookup = &alert.rule().lookup;
    let start = now + i64::from(lookup.before) + i64::from(lookup.after);
    lookup.after == 0 || (start + every >= first && start - every <= last)
}
