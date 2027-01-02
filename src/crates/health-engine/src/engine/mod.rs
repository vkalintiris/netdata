// SPDX-License-Identifier: GPL-3.0-or-later
//! Attaches rules to the charts of a node, evaluates them when they are due, and decides what to notify.

mod alert;
mod node;
mod notifications;
mod rules;
mod variables;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub use alert::{Alert, Flags};
pub use node::{
    Answer, Chart, ChartId, Collection, Event, Made, Message, Node, Others, Outbox, Part, Reading,
    Reminder, Resolved, Status, Unsent,
};
pub use notifications::Pass;
pub use rules::{Rules, Shared};
pub use variables::Explained;

use crate::expression::{Error, Workspace};
use crate::silencers::{Silence, Silencers, Subject};
use notifications::{Transition, Waiting};

/// Seconds that an alert stays when its chart is not collected any more.
const OBSOLETE_AFTER: i64 = 60;

/// The alerts of one node.
///
/// Each method is one step: between two of them the node is free to do what takes long, such as to save the log, to look for
/// the number of an alert, or to run scripts.
#[derive(Debug)]
pub struct Engine<S> {
    pub silencers: Arc<Silencers>,

    /// In the order in which they were made: an alert that uses another one sees its value of this pass if the other
    /// one is older. A deleted alert leaves a hole.
    /// Each has its own memory: a table of them would be half empty, and leave holes on the heap as it grows.
    alerts: Vec<Option<Box<Alert<S>>>>,
    holes: usize,
    of_chart: HashMap<ChartId, Vec<usize>>,
    of_name: HashMap<Arc<[u8]>, BTreeSet<usize>>,
    /// By the number of the alert: a new event takes the place of one that waits.
    waiting: HashMap<u32, Waiting>,
    /// How many events there were: they are decided from the last to the first.
    events: u64,
    workspace: Workspace,
}

impl<S> Default for Engine<S> {
    fn default() -> Self {
        Self {
            silencers: Arc::default(),
            alerts: Vec::new(),
            holes: 0,
            of_chart: HashMap::new(),
            of_name: HashMap::new(),
            waiting: HashMap::new(),
            events: 0,
            workspace: Workspace::default(),
        }
    }
}

impl<S> Engine<S> {
    pub fn alerts(&self) -> impl Iterator<Item = &Alert<S>> {
        self.alerts.iter().flatten().map(Box::as_ref)
    }

    /// An entry of the log from before a restart that no notification was decided for. The oldest comes first.
    pub fn restore(&mut self, alert: u32, entry: u32, due: i64) {
        self.wait(alert, Waiting::removed(entry, due));
    }

    /// The rules that fit a chart, without those whose alerts it has.
    pub fn missing(&self, id: ChartId, mut matching: Vec<Arc<Shared>>) -> Vec<Arc<Shared>> {
        matching.retain(|shared| !self.has(id, &shared.name));
        matching
    }

    fn has(&self, chart: ChartId, name: &[u8]) -> bool {
        let of_chart = self.of_chart.get(&chart).into_iter().flatten();
        let mut alerts = of_chart.flat_map(|place| &self.alerts[*place]);
        alerts.any(|alert| *alert.shared.name == *name)
    }

    /// A chart has one alert of a name: the first of several rules wins.
    pub fn attach(
        &mut self,
        chart: ChartId,
        shared: &Arc<Shared>,
        node: &mut impl Node<Shown = S>,
    ) {
        if self.has(chart, &shared.name) {
            return;
        }
        let Some(made) = node.make(chart, shared) else {
            return;
        };

        let now = node.clock();
        let mut alert = Alert::new(shared.clone(), chart, made, now);
        alert.fill_texts(node.collection(chart).labels_version, node);

        let place = self.alerts.len();
        self.alerts.push(Some(Box::new(alert)));
        self.of_chart.entry(chart).or_default().push(place);
        let of_name = self.of_name.entry(shared.name.clone()).or_default();
        of_name.insert(place);
        let made = Transition {
            old: Status::Removed,
            new: Status::Uninitialized,
            old_value: f64::NAN,
            value: f64::NAN,
            time: now,
            delay: 0,
        };
        self.change(place, &made, node);
        if let Some(alert) = &self.alerts[place] {
            node.appear(alert);
        }
    }

    fn publish(&self, place: usize, node: &mut impl Node<Shown = S>) {
        if let Some(alert) = &self.alerts[place] {
            node.publish(alert);
        }
    }

    /// The rules of a name changed.
    pub fn detach_name(&mut self, name: &[u8], node: &mut impl Node<Shown = S>) {
        for place in self.of_name.remove(name).unwrap_or_default() {
            if let Some(alert) = self.delete(place, node)
                && let Some(places) = self.of_chart.get_mut(&alert.chart)
            {
                places.retain(|other| *other != place);
            }
        }
        self.fill_holes();
    }

    /// The node is not collected any more, or all rules changed.
    pub fn detach_all(&mut self, node: &mut impl Node<Shown = S>) {
        for place in 0..self.alerts.len() {
            self.delete(place, node);
        }
        // not `clear`: a node that does not come back would keep the memory
        self.alerts = Vec::new();
        self.holes = 0;
        self.of_chart = HashMap::new();
        self.of_name = HashMap::new();
        self.workspace = Workspace::default();
    }

    /// The labels or the name of the chart changed, or it does not exist any more: the node is not asked for it again.
    pub fn detach_chart(&mut self, chart: ChartId, node: &mut impl Node<Shown = S>) {
        for place in self.of_chart.remove(&chart).unwrap_or_default() {
            if let Some(alert) = self.delete(place, node)
                && let Some(places) = self.of_name.get_mut(&alert.shared.name)
            {
                places.remove(&place);
            }
        }
        self.fill_holes();
    }

    /// Evaluates the alerts that are due. `None` if the node ended the pass.
    pub fn run(&mut self, now: i64, node: &mut impl Node<Shown = S>) -> Option<Pass> {
        let mut next = None;
        let mut any = false;
        for place in 0..self.alerts.len() {
            if !node.goes_on() {
                return None;
            }
            any |= self.compute_value(place, now, &mut next, node);
        }
        if any {
            for place in 0..self.alerts.len() {
                if !node.goes_on() {
                    return None;
                }
                self.decide_status(place, now, &mut next, node);
            }
        }
        Some(self.finish(now, any, next, node))
    }

    /// The indexes are left to the caller.
    fn delete(&mut self, place: usize, node: &mut impl Node<Shown = S>) -> Option<Box<Alert<S>>> {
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
        let alert = self.alerts[place].take()?;
        node.unmake(&alert.shown);
        self.holes += 1;
        Some(alert)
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
        node: &mut impl Node<Shown = S>,
    ) -> bool {
        let shown =
            |alert: &Option<Box<Alert<S>>>| alert.as_ref().map(|alert| (alert.flags, alert.status));
        let before = shown(&self.alerts[place]);
        let is_due = self.compute_value_if_due(place, now, next, node);
        // the others are shown after the second half
        if !is_due && shown(&self.alerts[place]) != before {
            self.publish(place, node);
        }
        is_due
    }

    fn compute_value_if_due(
        &mut self,
        place: usize,
        now: i64,
        next: &mut Option<i64>,
        node: &mut impl Node<Shown = S>,
    ) -> bool {
        let Some(alert) = &mut self.alerts[place] else {
            return false;
        };
        let collection = node.collection(alert.chart);
        if alert.labels_version != collection.labels_version {
            alert.fill_texts(collection.labels_version, node);
        }

        let silence = if self.silencers.are_set() {
            let chart = node.chart(alert.chart);
            self.silencers.silence(Subject {
                alert: &alert.shared.name,
                chart: &chart.id,
                context: &chart.context,
                host: &node.host(),
            })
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
        if alert.rule().after != 0 {
            let answer = node.query(&alert.shown, alert.chart);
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
    fn remove(&mut self, place: usize, node: &mut impl Node<Shown = S>) {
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
        node: &mut impl Node<Shown = S>,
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
            let is_up = status > old;
            let mut wait = if is_up { delay.up } else { delay.down };
            // The steps of an alert that begins to work, as from uninitialized to clear, notify nobody: they must not
            // make the delay of the first real change longer.
            if status.is_raised() || (old.is_raised() && status == Status::Clear) {
                if now > alert.delay_until {
                    alert.delay_up = delay.up;
                    alert.delay_down = delay.down;
                } else {
                    alert.delay_up = delay.after_change(alert.delay_up);
                    alert.delay_down = delay.after_change(alert.delay_down);
                }
                wait = if is_up {
                    alert.delay_up
                } else {
                    alert.delay_down
                };
                alert.last_delay = wait;
                alert.delay_until = now.saturating_add(wait.into());
            }
            let decided = Transition {
                old,
                new: status,
                old_value: alert.old_value,
                value: alert.value,
                time: now,
                delay: wait,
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
        self.publish(place, node);
    }

    /// `None` if the rule has no such expression.
    fn evaluate(
        &mut self,
        place: usize,
        part: Part,
        node: &mut impl Node<Shown = S>,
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
                node.resolved(&alert.shown, name, resolved);
                resolved.map(|resolved| resolved.value)
            });
            node.evaluated(&alert.shown, part, result, workspace.log());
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

fn is_due<S>(
    alert: &Alert<S>,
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
    let rule = alert.rule();
    let start = now + i64::from(rule.before) + i64::from(rule.after);
    rule.after == 0 || (start + every >= first && start - every <= last)
}
