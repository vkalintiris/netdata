// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of the rules, from one evaluation to the next.
//!
//! An ordinary rule is judged as Prometheus judges it: a row is a raised alert, no row is none. A rule with levels has a row
//! for everything that it watches, so no row means that the data is missing. Both go through the same steps.
use crate::{
    file::{File, Rule},
    query::{DIMENSION, Labels, Query, Row},
    settings::{Level, Limit, NoData, Override, RAISED, Settings, effective},
    template::{Context, Template},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Where the rows come from.
pub trait Data {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String>;

    /// Whether what the alert watched was taken away on purpose, such as a disk that is not mounted any more. Asked only when
    /// its row is missing.
    fn removed(&self, rule: &Rule, labels: &Labels, time_ms: i64) -> bool;
}

/// One alert: a rule, for one set of labels. All that was decided about it is here, so a saved alert goes on after a restart
/// as if nothing had happened.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Alert {
    /// With `alertname`.
    pub labels: Labels,
    pub annotations: Labels,
    /// The last one that there was. None before the first.
    #[serde(with = "value_as_text")]
    pub value: Option<f64>,
    /// What the values say, without `no_data`. An ordinary rule knows only clear and warning, and calls the second firing.
    pub level: Level,
    /// The level of `no_data`, while data is missing.
    pub no_data_level: Level,
    pub no_data_since_ms: Option<i64>,
    /// Since when the condition of each level holds. A raised level keeps the time from which it was counted.
    pub since_ms: [Option<i64>; 2],
    /// When the alert was last raised from clear.
    pub raised_ms: Option<i64>,
    /// Since when a raised alert is well again, while `keep_firing_for` holds it.
    pub calm_since_ms: Option<i64>,
    /// The level in the last message.
    pub told: Level,
    judged_by: Basis,
}

/// JSON has neither NaN nor infinity.
mod value_as_text {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(value: &Option<f64>, to: S) -> Result<S::Ok, S::Error> {
        value.map(|value| value.to_string()).serialize(to)
    }

    pub fn deserialize<'a, D: Deserializer<'a>>(from: D) -> Result<Option<f64>, D::Error> {
        let text = Option::<String>::deserialize(from)?;
        text.map(|text| text.parse().map_err(D::Error::custom))
            .transpose()
    }
}

/// What the level of an alert was decided with. When it changes, the level is decided again.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Basis {
    query: String,
    limits: Vec<String>,
}

impl Alert {
    pub fn shown(&self) -> Level {
        self.level.max(self.no_data_level)
    }

    /// The condition holds, but not for long enough yet.
    pub fn is_pending(&self) -> bool {
        self.level == Level::Clear && self.since_ms.iter().any(Option::is_some)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    /// The value, or for how long it was so.
    Value,
    NoData,
    /// The rule or an override is another one now, or is gone.
    RuleChanged,
    Removed,
}

/// What a person is told: the level of an alert changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub time_ms: i64,
    pub labels: Labels,
    pub annotations: Labels,
    pub value: Option<f64>,
    pub from: Level,
    pub to: Level,
    pub reason: Reason,
    pub notify: Option<String>,
}

struct Running {
    rule: Rule,
    alerts: BTreeMap<Labels, Alert>,
    /// Only for a rule with its own interval. The others run with their group.
    last_run_ms: Option<i64>,
    /// Why the last evaluation failed. The alerts are then as they were before it.
    error: Option<String>,
}

struct RunningGroup {
    file: String,
    name: String,
    interval_ms: i64,
    query_offset_ms: i64,
    limit: usize,
    last_run_ms: Option<i64>,
    rules: Vec<Running>,
}

pub struct Engine {
    groups: Vec<RunningGroup>,
    overrides: Vec<Override>,
    /// Raised alerts of rules that are gone. The next run tells it.
    orphans: Vec<Alert>,
}

/// The state of all rules, to go on after a restart or with changed files.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Saved(Vec<SavedGroup>);

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SavedGroup {
    file: String,
    name: String,
    last_run_ms: Option<i64>,
    rules: Vec<SavedRule>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SavedRule {
    name: String,
    label_texts: Labels,
    last_run_ms: Option<i64>,
    error: Option<String>,
    alerts: Vec<Alert>,
}

/// What an evaluation found out about one alert.
enum Seen {
    /// Which levels the value raises, and which it lets stay.
    Judged {
        raises: [bool; 2],
        stays: [bool; 2],
    },
    Nothing,
}

const CALM: Seen = Seen::Judged {
    raises: [false; 2],
    stays: [false; 2],
};

impl Engine {
    /// `files` are names and contents. An override in an earlier file comes before those in later ones. A rule goes on with the
    /// state of the rule that had its file, group, name and labels; of several equal ones the first with the first.
    pub fn new(
        files: Vec<(String, File)>,
        default_interval_ms: i64,
        saved: Saved,
    ) -> Result<Self, String> {
        let mut saved = saved.0;
        let mut left = Vec::new();
        let (mut groups, mut overrides) = (Vec::new(), Vec::new());
        for (file, content) in files {
            for group in content.groups {
                let same = |old: &SavedGroup| old.file == file && old.name == group.name;
                let old = saved.iter().position(same).map(|index| saved.remove(index));
                let last_run_ms = old.as_ref().and_then(|old| old.last_run_ms);
                let mut old = old.map_or_else(Vec::new, |old| old.rules);
                let resume = |rule: Rule| {
                    let same = |old: &SavedRule| {
                        old.name == rule.name && old.label_texts == rule.label_texts
                    };
                    let old = old.iter().position(same).map(|index| old.remove(index));
                    let (last_run_ms, error, alerts) = old.map_or_else(Default::default, |old| {
                        (old.last_run_ms, old.error, old.alerts)
                    });
                    Running {
                        rule,
                        alerts: alerts
                            .into_iter()
                            .map(|alert| (alert.labels.clone(), alert))
                            .collect(),
                        last_run_ms,
                        error,
                    }
                };
                groups.push(RunningGroup {
                    rules: group.rules.into_iter().map(resume).collect(),
                    file: file.clone(),
                    name: group.name,
                    interval_ms: group.interval_ms.unwrap_or(default_interval_ms),
                    query_offset_ms: group.query_offset_ms,
                    limit: group.limit,
                    last_run_ms,
                });
                left.extend(old);
            }
            overrides.extend(content.overrides);
        }
        left.extend(saved.into_iter().flat_map(|group| group.rules));
        let left = left.into_iter().flat_map(|rule| rule.alerts);
        let engine = Self {
            groups,
            overrides,
            orphans: left.filter(|alert| alert.told > Level::Clear).collect(),
        };
        engine.check_overrides().map(|()| engine)
    }

    /// An override must have a rule, and must make sense for it.
    fn check_overrides(&self) -> Result<(), String> {
        for change in &self.overrides {
            let mut known = false;
            for running in self
                .rules()
                .filter(|running| running.rule.name == change.alert)
            {
                known = true;
                let problem = |error| format!("the override of {}: {error}", change.alert);
                change.apply(&running.rule.settings).map_err(problem)?;
            }
            if !known {
                return Err(format!(
                    "the override of {}: there is no such alert",
                    change.alert
                ));
            }
        }
        Ok(())
    }

    fn rules(&self) -> impl Iterator<Item = &Running> {
        self.groups.iter().flat_map(|group| &group.rules)
    }

    pub fn save(&self) -> Saved {
        let rule = |running: &Running| SavedRule {
            name: running.rule.name.clone(),
            label_texts: running.rule.label_texts.clone(),
            last_run_ms: running.last_run_ms,
            error: running.error.clone(),
            alerts: running.alerts.values().cloned().collect(),
        };
        let group = |group: &RunningGroup| SavedGroup {
            file: group.file.clone(),
            name: group.name.clone(),
            last_run_ms: group.last_run_ms,
            rules: group.rules.iter().map(rule).collect(),
        };
        Saved(self.groups.iter().map(group).collect())
    }

    /// Each rule with its alerts, and with the error of its last evaluation.
    pub fn alerts(&self) -> impl Iterator<Item = (&Rule, &BTreeMap<Labels, Alert>, Option<&str>)> {
        self.rules()
            .map(|running| (&running.rule, &running.alerts, running.error.as_deref()))
    }

    /// Evaluates the rules that are due: those for which a multiple of their interval has come since their last run.
    pub fn run(&mut self, time_ms: i64, data: &impl Data) -> Vec<Message> {
        let mut messages = Vec::new();
        for alert in std::mem::take(&mut self.orphans) {
            messages.push(ending(&alert, time_ms, Reason::RuleChanged, None));
        }
        for group in &mut self.groups {
            let group_is_due = is_due(&mut group.last_run_ms, group.interval_ms, time_ms);
            for running in &mut group.rules {
                let due = match running.rule.every_ms {
                    None => group_is_due,
                    Some(every_ms) => is_due(&mut running.last_run_ms, every_ms, time_ms),
                };
                if !due {
                    continue;
                }
                let result = running.evaluate(
                    time_ms,
                    group.query_offset_ms,
                    group.limit,
                    &self.overrides,
                    data,
                );
                running.error = match result {
                    Ok(more) => {
                        messages.extend(more);
                        None
                    }
                    Err(error) => Some(error),
                };
            }
        }
        messages
    }
}

/// Whether another multiple of the interval has come since the last run, which is now when it has.
fn is_due(last_run_ms: &mut Option<i64>, interval_ms: i64, time_ms: i64) -> bool {
    let slot = |time: i64| time.div_euclid(interval_ms);
    let due = last_run_ms.is_none_or(|last| slot(last) < slot(time_ms));
    if due {
        *last_run_ms = Some(time_ms);
    }
    due
}

fn ending(alert: &Alert, time_ms: i64, reason: Reason, notify: Option<String>) -> Message {
    Message {
        time_ms,
        labels: alert.labels.clone(),
        annotations: alert.annotations.clone(),
        value: alert.value,
        from: alert.told,
        to: Level::Clear,
        reason,
        notify,
    }
}

/// The labels that say what a series is, not whom it is about.
fn is_reserved(name: &str) -> bool {
    matches!(name, "__name__" | "__type__" | "__unit__")
}

/// A text that cannot be written says why. It must not stop the alert.
fn expand(template: &Template, context: &Context<'_>) -> String {
    template
        .expand(context)
        .unwrap_or_else(|error| format!("<error expanding template: {error}>"))
}

/// A row, and the identity of its alert.
struct Subject {
    row: Row,
    annotations: Labels,
}

impl Running {
    fn subjects(&self, rows: Vec<Row>) -> Result<BTreeMap<Labels, Subject>, String> {
        let rule = &self.rule;
        let mut subjects = BTreeMap::new();
        for row in rows {
            let context = Context {
                labels: &row.labels,
                value: row.value,
            };
            let mut labels: BTreeMap<_, _> = row.labels.iter().cloned().collect();
            for (name, template) in &rule.labels {
                labels.insert(name.clone(), expand(template, &context));
            }
            labels.insert("alertname".into(), rule.name.clone());
            labels.retain(|name, value| !value.is_empty() && !is_reserved(name));
            let mut annotations = Labels::new();
            for (name, template) in &rule.annotations {
                annotations.push((name.clone(), expand(template, &context)));
            }
            let subject = Subject { row, annotations };
            if subjects
                .insert(labels.into_iter().collect(), subject)
                .is_some()
            {
                return Err(
                    "two rows of the answer have the same labels, so they would be one alert"
                        .into(),
                );
            }
        }
        Ok(subjects)
    }

    fn evaluate(
        &mut self,
        time_ms: i64,
        offset_ms: i64,
        limit: usize,
        overrides: &[Override],
        data: &impl Data,
    ) -> Result<Vec<Message>, String> {
        let rule = &self.rule;
        let at_ms = time_ms - offset_ms;
        // All that can fail comes before the first change.
        let mut guards = Guards::default();
        for guard in rule.when.iter().chain(
            rule.settings
                .limits
                .iter()
                .flatten()
                .filter_map(|limit| limit.when.as_ref()),
        ) {
            guards.add(guard, data, at_ms)?;
        }
        let mut subjects = self.subjects(data.rows(&rule.query, at_ms)?)?;
        let mut judged = Vec::new();
        for labels in self
            .alerts
            .keys()
            .filter(|labels| !subjects.contains_key(*labels))
        {
            judged.push((labels.clone(), None));
        }
        while let Some((labels, subject)) = subjects.pop_first() {
            judged.push((labels, Some(subject)));
        }
        let mut settings = Vec::new();
        for (labels, _) in &judged {
            let own = effective(&rule.settings, overrides, &rule.name, labels)?;
            for guard in own
                .limits
                .iter()
                .flatten()
                .filter_map(|limit| limit.when.as_ref())
            {
                guards.add(guard, data, at_ms)?;
            }
            settings.push(own);
        }
        let leveled = rule.settings.has_levels();
        if leveled && limit > 0 && judged.len() > limit {
            return Err(format!(
                "the rule has {} alerts, and its group allows {limit}",
                judged.len()
            ));
        }

        let mut messages = Vec::new();
        for ((labels, subject), settings) in judged.into_iter().zip(settings) {
            let basis = Basis {
                query: rule.query.text.clone(),
                limits: settings
                    .limits
                    .iter()
                    .map(|limit| describe(limit.as_ref()))
                    .chain(rule.when.iter().map(|when| when.text.clone()))
                    .collect(),
            };
            let is_new = !self.alerts.contains_key(&labels);
            if is_new && !settings.enabled {
                continue;
            }
            let alert = self
                .alerts
                .entry(labels.clone())
                .or_insert_with(|| Alert::new(labels.clone(), basis.clone()));
            let missing = leveled && subject.is_none();
            let changed = !settings.enabled || (missing && alert.judged_by.query != basis.query);
            let gone = if changed {
                Some(Reason::RuleChanged)
            } else if missing && data.removed(rule, &labels, at_ms) {
                Some(Reason::Removed)
            } else {
                None
            };
            if let Some(reason) = gone {
                if alert.told > Level::Clear {
                    messages.push(ending(alert, time_ms, reason, settings.notify.clone()));
                }
                self.alerts.remove(&labels);
                continue;
            }

            let seen = match &subject {
                _ if !leveled => ordinary(subject.is_some()),
                Some(subject) => guards.judge(rule, &settings, &subject.row),
                None if settings.no_data == NoData::Clear => CALM,
                None => Seen::Nothing,
            };
            if let Some(subject) = subject {
                alert.annotations = subject.annotations;
                alert.value = Some(subject.row.value);
            }
            let mut reason = Reason::Value;
            if leveled && alert.judged_by != basis && alert.judge_again(&seen) {
                reason = Reason::RuleChanged;
            }
            if !matches!(seen, Seen::Nothing) {
                alert.judged_by = basis;
            }
            if alert.step(&seen, &settings, leveled, time_ms) {
                reason = Reason::RuleChanged;
            }
            if alert.no_data_level > alert.level {
                reason = Reason::NoData;
            }
            let shown = alert.shown();
            if shown != alert.told {
                messages.push(Message {
                    to: shown,
                    ..ending(alert, time_ms, reason, settings.notify.clone())
                });
                alert.told = shown;
            }
            if !leveled && alert.level == Level::Clear && !alert.is_pending() {
                self.alerts.remove(&labels);
            }
        }
        if !leveled && limit > 0 && self.alerts.len() > limit {
            // As in Prometheus: a part of the alerts would look like all of them.
            let count = self.alerts.len();
            self.alerts.clear();
            return Err(format!(
                "the rule has {count} alerts, and its group allows {limit}"
            ));
        }
        Ok(messages)
    }
}

/// A level in words, to see whether it changed.
fn describe(limit: Option<&Limit>) -> String {
    let Some(limit) = limit else {
        return String::new();
    };
    let when = limit.when.as_ref().map(|when| &when.text);
    format!(
        "{:?} {:?} {:?} {when:?}",
        limit.comparison, limit.limit, limit.clear
    )
}

fn ordinary(row: bool) -> Seen {
    Seen::Judged {
        raises: [row, false],
        stays: [row, false],
    }
}

/// The answers of the `when` queries of a rule, by their text.
#[derive(Default)]
struct Guards(BTreeMap<String, Vec<Row>>);

impl Guards {
    fn add(&mut self, query: &Query, data: &impl Data, time_ms: i64) -> Result<(), String> {
        if !self.0.contains_key(&query.text) {
            let rows = data
                .rows(query, time_ms)
                .map_err(|error| format!("when: {error}"))?;
            self.0.insert(query.text.clone(), rows);
        }
        Ok(())
    }

    /// Whether the guard has a row for the subject: one whose labels the subject all has. So a guard can speak of a node, and
    /// the rule of its disks. A dimension that the guard names is not compared: it is about another value of the same chart.
    fn allows(&self, query: Option<&Query>, subject: &Row) -> bool {
        let Some(query) = query else {
            return true;
        };
        let names_dimension = query.names_dimension();
        let about = |row: &Row| {
            let mut labels = row.labels.iter().filter(|label| {
                !is_reserved(&label.0) && !(names_dimension && DIMENSION.contains(&&*label.0))
            });
            labels.all(|label| subject.labels.contains(label))
        };
        self.0[&query.text].iter().any(about)
    }

    fn judge(&self, rule: &Rule, settings: &Settings, row: &Row) -> Seen {
        if !self.allows(rule.when.as_ref(), row) {
            return CALM;
        }
        if row.value.is_nan() {
            return match settings.no_data {
                NoData::Clear => CALM,
                _ => Seen::Nothing,
            };
        }
        let test = |holds: fn(&Limit, f64) -> bool| {
            let holds =
                |limit: &Limit| self.allows(limit.when.as_ref(), row) && holds(limit, row.value);
            [0, 1].map(|index: usize| settings.limits[index].as_ref().is_some_and(holds))
        };
        Seen::Judged {
            raises: test(Limit::raises),
            stays: test(Limit::stays),
        }
    }
}

impl Alert {
    fn new(labels: Labels, judged_by: Basis) -> Self {
        Self {
            labels,
            annotations: Labels::new(),
            value: None,
            level: Level::Clear,
            no_data_level: Level::Clear,
            no_data_since_ms: None,
            since_ms: [None; 2],
            raised_ms: None,
            calm_since_ms: None,
            told: Level::Clear,
            judged_by,
        }
    }

    /// The rule is another one now: a level stays only if the value would raise it. True when that lowers the level.
    fn judge_again(&mut self, seen: &Seen) -> bool {
        let Seen::Judged { raises, .. } = seen else {
            return false;
        };
        let before = self.level;
        self.level = highest(|index| raises[index] && RAISED[index] <= before);
        self.calm_since_ms = None;
        self.level < before
    }

    /// True when a raised alert has to wait again, because the rule has a longer `for` now.
    fn step(&mut self, seen: &Seen, settings: &Settings, leveled: bool, time_ms: i64) -> bool {
        let Seen::Judged { raises, stays } = seen else {
            // The level is frozen, and what was being counted starts again with the data.
            let since = *self.no_data_since_ms.get_or_insert(time_ms);
            self.calm_since_ms = None;
            for (index, start) in self.since_ms.iter_mut().enumerate() {
                if RAISED[index] > self.level {
                    *start = None;
                }
            }
            self.no_data_level = match settings.no_data {
                NoData::Raise(after) => {
                    highest(|index| after[index].is_some_and(|after| time_ms - since >= after))
                }
                _ => Level::Clear,
            };
            return false;
        };
        self.no_data_since_ms = None;
        self.no_data_level = Level::Clear;
        for index in [0, 1] {
            if raises[index] {
                self.since_ms[index].get_or_insert(time_ms);
            }
        }
        let long =
            |start: Option<i64>| start.is_some_and(|start| time_ms - start >= settings.hold_ms);
        let before = self.level;
        let next = highest(|index| {
            (stays[index] && RAISED[index] <= before)
                || (raises[index] && long(self.since_ms[index]))
        });
        if next > Level::Clear {
            self.level = next;
            self.calm_since_ms = None;
        } else if before > Level::Clear {
            let calm = *self.calm_since_ms.get_or_insert(time_ms);
            if time_ms - calm >= settings.keep_firing_ms {
                self.level = Level::Clear;
                self.calm_since_ms = None;
            }
        }
        // Prometheus: a longer `for` makes a firing alert wait again.
        let waits = !leveled && self.level > Level::Clear && !long(self.since_ms[0]);
        if waits {
            self.level = Level::Clear;
            self.calm_since_ms = None;
        }
        for index in [0, 1] {
            if !raises[index] && RAISED[index] > self.level && !waits {
                self.since_ms[index] = None;
            }
        }
        match self.level {
            Level::Clear => self.raised_ms = None,
            _ => _ = self.raised_ms.get_or_insert(time_ms),
        }
        waits
    }
}

fn highest(holds: impl Fn(usize) -> bool) -> Level {
    let index = (0..RAISED.len()).rev().find(|index| holds(*index));
    index.map_or(Level::Clear, |index| RAISED[index])
}
