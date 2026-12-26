// SPDX-License-Identifier: GPL-3.0-or-later
//! The alerts of the rules, from one evaluation to the next.
//!
//! An ordinary rule is judged as Prometheus judges it: a row is a raised alert, no row is none. A rule with levels has a row
//! for everything that it watches, so no row means that the data is missing. Both go through the same steps.
use crate::{
    file::{File, Rule},
    query::{DIMENSION, Labels, Query, Row},
    settings::{Level, Limit, NoData, Override, RAISED, Settings, effective, general},
    template::{Context, Template},
};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
};
use twox_hash::XxHash64;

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
    /// Of all alerts that this engine and those before it had, only this one has it.
    pub id: u32,
    /// With `alertname`.
    pub labels: Labels,
    pub annotations: Labels,
    /// The one of the value.
    pub unit: String,
    /// The last one that there was. None before the first.
    #[serde(with = "value_as_text")]
    pub value: Option<f64>,
    /// When that was.
    pub value_ms: Option<i64>,
    /// What the values say, without `no_data`. An ordinary rule only knows whether it fires; that is critical when the alert
    /// has the label `severity: critical`, else warning.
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
    /// The level in the last message, and who got it.
    pub told: Level,
    told_to: Option<String>,
    notify_clear: bool,
    judged_by: Basis,
}

/// JSON has neither NaN nor infinity.
pub mod value_as_text {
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

/// What the level of an alert was decided with, as hashes of the texts. When it changes, the level is decided again.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Basis {
    query: u64,
    limits: u64,
}

impl Basis {
    fn new(rule: &Rule, settings: &Settings) -> Self {
        let text = |limit: &Option<Limit>| limit.as_ref().map(Limit::to_string).unwrap_or_default();
        let when = rule.when.as_ref().map(|when| &*when.text);
        let [warning, critical] = settings.limits.each_ref().map(text);
        let limits = [&*warning, &*critical, when.unwrap_or_default()].join("\0");
        Self {
            query: XxHash64::oneshot(0, rule.query.text.as_bytes()),
            limits: XxHash64::oneshot(0, limits.as_bytes()),
        }
    }
}

impl Alert {
    pub fn shown(&self) -> Level {
        self.level.max(self.no_data_level)
    }

    /// Another one when anything was decided about the alert. The value and the texts made from it change all the time, and do not
    /// count.
    pub fn fingerprint(&self) -> u64 {
        let Self {
            id: _,
            labels: _,
            annotations: _,
            unit: _,
            value: _,
            value_ms: _,
            level,
            no_data_level,
            no_data_since_ms,
            since_ms,
            raised_ms,
            calm_since_ms,
            told,
            told_to,
            notify_clear,
            judged_by: Basis { query, limits },
        } = self;
        let levels = (level, no_data_level, told, told_to, notify_clear);
        let times = (no_data_since_ms, since_ms, raised_ms, calm_since_ms);
        XxHash64::oneshot(
            0,
            format!("{levels:?} {times:?} {query} {limits}").as_bytes(),
        )
    }

    /// What the log has first of an alert that is well.
    pub fn beginning(&self, time_ms: i64) -> Message {
        Message {
            is_sent: false,
            ..ending(self, time_ms, Reason::Value)
        }
    }

    /// The condition holds, but not for long enough yet.
    pub fn is_pending(&self) -> bool {
        self.level == Level::Clear && self.since_ms.iter().any(Option::is_some)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Reason {
    /// The value, or for how long it was so.
    Value,
    NoData,
    /// The rule or an override is another one now, or is gone.
    RuleChanged,
    /// The rule has more alerts than its group allows, and then an ordinary rule has none.
    Limit,
    Removed,
}

/// What a person is told: the level of an alert changed.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Message {
    /// The number of the alert.
    pub alert: u32,
    pub time_ms: i64,
    pub labels: Labels,
    pub annotations: Labels,
    pub unit: String,
    #[serde(with = "value_as_text")]
    pub value: Option<f64>,
    pub from: Level,
    pub to: Level,
    /// When the alert was last raised from clear.
    pub raised_ms: Option<i64>,
    pub reason: Reason,
    pub notify: Option<String>,
    /// False for an end that only the log and the dashboard tell.
    pub is_sent: bool,
}

pub struct Running {
    rule: Rule,
    pub alerts: BTreeMap<Labels, Alert>,
    pub last_run_ms: Option<i64>,
    /// Why the last evaluation failed; the alerts are then as they were before it. Or which part of the rule does not work.
    pub error: Option<String>,
}

pub struct RunningGroup {
    file: String,
    name: String,
    pub interval_ms: i64,
    query_offset_ms: i64,
    limit: usize,
    pub last_run_ms: Option<i64>,
    pub rules: Vec<Running>,
}

/// An alert and its rule.
pub struct Described<'a> {
    pub file: &'a str,
    pub rule: &'a Rule,
    /// How often the rule runs.
    pub every_ms: i64,
    pub alert: &'a Alert,
}

pub struct Engine {
    groups: Vec<RunningGroup>,
    overrides: Vec<Override>,
    /// Rules that are gone, with their raised alerts. The next run tells that these end.
    gone: Vec<SavedRule>,
    next_id: u32,
}

/// One run of the engine.
struct Pass<'a, D> {
    time_ms: i64,
    data: &'a D,
    overrides: &'a [Override],
    next_id: &'a mut u32,
    messages: Vec<Message>,
}

/// The state of all rules, to go on after a restart or with changed files.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Saved {
    /// File, group, and when the group ran.
    groups: Vec<(String, String, Option<i64>)>,
    rules: Vec<SavedRule>,
    /// The number of the next new alert.
    next_id: u32,
}

impl Saved {
    /// For an engine without a past.
    pub fn starting_at(next_id: u32) -> Self {
        Self {
            next_id,
            ..Self::default()
        }
    }

    /// The way back from [`Engine::save_rules`] and [`Engine::keyed_alerts`].
    pub fn add_alerts(&mut self, alerts: impl IntoIterator<Item = (u64, Alert)>) {
        let places = self.keys().into_iter().zip(0..);
        let places: HashMap<u64, usize> = places.collect();
        for (key, alert) in alerts {
            if let Some(&place) = places.get(&key) {
                self.rules[place].alerts.push(alert);
            }
        }
    }

    /// A number for each rule, that it has as long as its file, group, name, labels and query are the same.
    fn keys(&self) -> Vec<u64> {
        let mut same = HashMap::new();
        let key = |rule: &SavedRule| {
            let mut texts = vec![&*rule.file, &rule.group, &rule.name, &rule.query];
            let labels = rule.label_texts.iter();
            texts.extend(labels.flat_map(|(name, value)| [&**name, &**value]));
            let key = XxHash64::oneshot(0, texts.join("\0").as_bytes());
            let before: &mut u64 = same.entry(key).or_default();
            *before += 1;
            key.wrapping_add(*before)
        };
        self.rules.iter().map(key).collect()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SavedRule {
    file: String,
    group: String,
    name: String,
    label_texts: Labels,
    query: String,
    last_run_ms: Option<i64>,
    error: Option<String>,
    alerts: Vec<Alert>,
}

impl SavedRule {
    fn is_like(&self, rule: &Rule) -> bool {
        self.name == rule.name && self.label_texts == rule.label_texts
    }
}

/// What an evaluation found out about one alert.
enum Seen {
    /// Which levels the value raises, and which it lets stay.
    Judged {
        /// None: it would, but the data of its guard is missing.
        raises: [Option<bool>; 2],
        stays: [bool; 2],
        /// Data is missing that could change the level.
        lacks_data: bool,
    },
    Nothing,
}

const CALM: Seen = Seen::Judged {
    raises: [Some(false); 2],
    stays: [false; 2],
    lacks_data: false,
};

/// As in Prometheus: how much of a `for` is left at least after a time without evaluations, and after how long it starts again.
const GRACE_MS: i64 = 10 * 60_000;
const OUTAGE_MS: i64 = 60 * 60_000;

impl Engine {
    /// `files` are names and contents. An override in an earlier file comes before those in later ones. Rules go on with the
    /// state that is theirs, see [`Engine::resume`].
    pub fn new(files: Vec<(String, File)>, default_interval_ms: i64, saved: Saved) -> Self {
        let (mut groups, mut overrides) = (Vec::new(), Vec::new());
        for (file, content) in files {
            for group in content.groups {
                let same = |old: &&(String, String, _)| old.0 == file && old.1 == group.name;
                let running = |rule| Running {
                    rule,
                    alerts: BTreeMap::new(),
                    last_run_ms: None,
                    error: None,
                };
                groups.push(RunningGroup {
                    last_run_ms: saved.groups.iter().find(same).and_then(|old| old.2),
                    rules: group.rules.into_iter().map(running).collect(),
                    file: file.clone(),
                    name: group.name,
                    interval_ms: group.interval_ms.unwrap_or(default_interval_ms),
                    query_offset_ms: group.query_offset_ms,
                    limit: group.limit,
                });
            }
            overrides.extend(content.overrides);
        }
        let mut engine = Self {
            groups,
            overrides,
            gone: Vec::new(),
            next_id: saved.next_id,
        };
        engine.resume(saved.rules);
        engine
    }

    /// Gives each rule its state: that of the rule with its name and labels in its group, of several the first to the first, as
    /// in Prometheus. For a rule with levels, first the one with the same query counts, and at last one from another group or
    /// file; a person would else be told of an end and a new alert only because the files look different.
    fn resume(&mut self, mut saved: Vec<SavedRule>) {
        type Fits = fn(&SavedRule, &str, &str, &Rule) -> bool;
        let place: Fits =
            |old, file, group, rule| old.is_like(rule) && old.file == file && old.group == group;
        let same_rule: Fits = |old, file, group, rule| {
            let same = old.is_like(rule) && old.query == rule.query.text;
            same && rule.settings.has_levels() && old.file == file && old.group == group
        };
        let elsewhere: Fits = |old, _, _, rule| {
            old.is_like(rule) && old.query == rule.query.text && rule.settings.has_levels()
        };
        let mut resumed = Vec::new();
        for fits in [same_rule, place, elsewhere] {
            for (at, group) in self.groups.iter_mut().enumerate() {
                for (index, running) in group.rules.iter_mut().enumerate() {
                    if resumed.contains(&(at, index)) {
                        continue;
                    }
                    let fits = |old: &SavedRule| fits(old, &group.file, &group.name, &running.rule);
                    let Some(old) = saved.iter().position(fits).map(|index| saved.remove(index))
                    else {
                        continue;
                    };
                    resumed.push((at, index));
                    running.last_run_ms = old.last_run_ms;
                    running.error = old.error;
                    let alerts = old.alerts.into_iter();
                    running.alerts = alerts.map(|alert| (alert.labels.clone(), alert)).collect();
                }
            }
        }
        for rule in &mut saved {
            rule.alerts.retain(|alert| alert.told > Level::Clear);
        }
        saved.retain(|rule| !rule.alerts.is_empty());
        self.gone = saved;
    }

    /// Nothing was evaluated for some time, because the Agent was off. That time says nothing about the values, so it does not
    /// count for `for`, `keep_firing_for` and `no_data`. A raised alert stays raised.
    pub fn after_outage(&mut self, time_ms: i64) {
        for group in &mut self.groups {
            for running in &mut group.rules {
                let interval_ms = running.rule.every_ms.unwrap_or(group.interval_ms);
                let Some(last_ms) = running.last_run_ms else {
                    continue;
                };
                if time_ms.div_euclid(interval_ms) - last_ms.div_euclid(interval_ms) <= 1 {
                    continue; // no run was missed
                }
                for alert in running.alerts.values_mut() {
                    let (settings, _) = effective(&running.rule, &self.overrides, &alert.labels);
                    alert.after_outage(last_ms, time_ms, settings.hold_ms);
                }
            }
        }
    }

    /// What is wrong with the overrides. That is no reason to stop the alerts: an update can change or rename one. An override
    /// must make sense for all rules with its name, or for one of them when it is only for some labels: the others may have
    /// none of these alerts.
    pub fn override_problems(&self) -> Vec<String> {
        let problem = |change: &Override| {
            let rules = self.rules().map(|running| &running.rule);
            let rules = rules.filter(|rule| rule.name == change.alert);
            let results: Vec<_> = rules
                .map(|rule| match change.is_general() {
                    true => change.apply(rule, &rule.settings),
                    false => change.apply(rule, &general(rule, &self.overrides).0),
                })
                .collect();
            let fits_one = results.iter().any(Result::is_ok) && !change.is_general();
            match results.into_iter().find_map(Result::err) {
                Some(error) if !fits_one => Some(error),
                _ => self
                    .rules()
                    .all(|running| running.rule.name != change.alert)
                    .then(|| "there is no such alert".into()),
            }
        };
        let overrides = self.overrides.iter();
        overrides
            .filter_map(|change| {
                Some(format!(
                    "the override of {}: {}",
                    change.alert,
                    problem(change)?
                ))
            })
            .collect()
    }

    /// When [`Engine::run`] has something to do. None without rules.
    pub fn next_run_ms(&self, time_ms: i64) -> Option<i64> {
        let groups = self.groups.iter().map(|group| {
            let own = group.rules.iter().filter_map(|running| {
                Some(next_run_ms(
                    running.last_run_ms,
                    running.rule.every_ms?,
                    time_ms,
                ))
            });
            own.fold(
                next_run_ms(group.last_run_ms, group.interval_ms, time_ms),
                i64::min,
            )
        });
        let gone = self.gone.iter().map(|_| time_ms);
        groups.chain(gone).min()
    }

    fn rules(&self) -> impl Iterator<Item = &Running> {
        self.groups.iter().flat_map(|group| &group.rules)
    }

    pub fn save(&self) -> Saved {
        let mut saved = self.save_rules();
        for (rule, alerts) in saved.rules.iter_mut().zip(self.alerts_of_rules()) {
            rule.alerts = alerts.into_iter().cloned().collect();
        }
        saved
    }

    /// In the order of [`Engine::save_rules`].
    fn alerts_of_rules(&self) -> impl Iterator<Item = Vec<&Alert>> {
        let rules = self
            .rules()
            .map(|running| running.alerts.values().collect());
        rules.chain(self.gone.iter().map(|rule| rule.alerts.iter().collect()))
    }

    /// All alerts, each with a number for its rule, see [`Saved::add_alerts`]. To store only those that changed.
    pub fn keyed_alerts(&self, rules: &Saved) -> Vec<(u64, &Alert)> {
        let rules = rules.keys().into_iter().zip(self.alerts_of_rules());
        rules
            .flat_map(|(key, alerts)| alerts.into_iter().map(move |alert| (key, alert)))
            .collect()
    }

    /// The state without the alerts.
    pub fn save_rules(&self) -> Saved {
        let mut saved = Saved::starting_at(self.next_id);
        for group in &self.groups {
            let place = (group.file.clone(), group.name.clone(), group.last_run_ms);
            saved.groups.push(place);
            saved
                .rules
                .extend(group.rules.iter().map(|running| SavedRule {
                    file: group.file.clone(),
                    group: group.name.clone(),
                    name: running.rule.name.clone(),
                    label_texts: running.rule.label_texts.clone(),
                    query: running.rule.query.text.clone(),
                    last_run_ms: running.last_run_ms,
                    error: running.error.clone(),
                    alerts: Vec::new(),
                }));
        }
        saved.rules.extend(self.gone.iter().map(|rule| SavedRule {
            alerts: Vec::new(),
            ..rule.clone()
        }));
        saved
    }

    /// In the order of the files.
    pub fn groups(&self) -> &[RunningGroup] {
        &self.groups
    }

    /// Each rule with its alerts, and with the error of its last evaluation.
    pub fn alerts(&self) -> impl Iterator<Item = (&Rule, &BTreeMap<Labels, Alert>, Option<&str>)> {
        self.rules()
            .map(|running| (&running.rule, &running.alerts, running.error.as_deref()))
    }

    /// Each alert with what is known of its rule.
    pub fn described_alerts(&self) -> impl Iterator<Item = Described<'_>> {
        self.groups.iter().flat_map(|group| {
            group.rules.iter().flat_map(|running| {
                let alerts = running.alerts.values();
                alerts.map(|alert| Described {
                    file: &group.file,
                    rule: &running.rule,
                    every_ms: running.rule.every_ms.unwrap_or(group.interval_ms),
                    alert,
                })
            })
        })
    }

    /// Those of the rule, with the overrides for this alert.
    pub fn settings<'a>(&self, rule: &'a Rule, alert: &Alert) -> Cow<'a, Settings> {
        effective(rule, &self.overrides, &alert.labels).0
    }

    /// Tells the end of an alert whose rule is gone. When another rule raised the same alert in this run, as after a new name of
    /// the group, that one goes on in its place, and only a new level is worth telling.
    fn replace(&mut self, end: Message, messages: &mut Vec<Message>) {
        let raised = |message: &Message| {
            message.from == Level::Clear
                && message.labels == end.labels
                && message.notify == end.notify
        };
        let Some(at) = messages.iter().position(raised) else {
            messages.push(end);
            return;
        };
        let rules = self.groups.iter_mut().flat_map(|group| &mut group.rules);
        let mut alerts = rules.filter_map(|running| running.alerts.get_mut(&end.labels));
        if let Some(alert) = alerts.find(|alert| alert.id == messages[at].alert) {
            alert.id = end.alert;
            alert.raised_ms = end.raised_ms;
        }
        if messages[at].to == end.from {
            messages.remove(at);
        } else {
            messages[at] = Message {
                alert: end.alert,
                from: end.from,
                raised_ms: end.raised_ms,
                reason: end.reason,
                ..messages[at].clone()
            };
        }
    }

    /// Evaluates the rules that are due: those for which a multiple of their interval has come since their last run.
    pub fn run(&mut self, time_ms: i64, data: &impl Data) -> Vec<Message> {
        let mut pass = Pass {
            time_ms,
            data,
            overrides: &self.overrides,
            next_id: &mut self.next_id,
            messages: Vec::new(),
        };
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
                running.last_run_ms = Some(time_ms);
                let result = running.evaluate(&mut pass, group.query_offset_ms, group.limit);
                running.error = result.unwrap_or_else(Some);
            }
        }
        let mut messages = pass.messages;
        for rule in std::mem::take(&mut self.gone) {
            for alert in &rule.alerts {
                self.replace(ending(alert, time_ms, Reason::RuleChanged), &mut messages);
            }
        }
        messages
    }
}

/// Whether another multiple of the interval has come since the last run, which is now when it has. After the clock was set back
/// too: the old time may come again only much later.
fn is_due(last_run_ms: &mut Option<i64>, interval_ms: i64, time_ms: i64) -> bool {
    let due = next_run_ms(*last_run_ms, interval_ms, time_ms) == time_ms;
    if due {
        *last_run_ms = Some(time_ms);
    }
    due
}

/// Now, or when the next multiple of the interval comes.
fn next_run_ms(last_run_ms: Option<i64>, interval_ms: i64, time_ms: i64) -> i64 {
    let slot = |time: i64| time.div_euclid(interval_ms);
    match last_run_ms {
        Some(last) if slot(last) == slot(time_ms) => (slot(time_ms) + 1) * interval_ms,
        _ => time_ms,
    }
}

/// The end of an alert, to whom the alert was told.
fn ending(alert: &Alert, time_ms: i64, reason: Reason) -> Message {
    Message {
        alert: alert.id,
        time_ms,
        labels: alert.labels.clone(),
        annotations: alert.annotations.clone(),
        unit: alert.unit.clone(),
        value: alert.value,
        from: alert.told,
        to: Level::Clear,
        raised_ms: alert.raised_ms,
        reason,
        notify: alert.told_to.clone(),
        is_sent: alert.notify_clear,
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
        pass: &mut Pass<'_, impl Data>,
        offset_ms: i64,
        limit: usize,
    ) -> Result<Option<String>, String> {
        let Pass {
            time_ms,
            data,
            overrides,
            ref mut next_id,
            ref mut messages,
        } = *pass;
        let rule = &self.rule;
        let at_ms = time_ms - offset_ms;
        // All that can fail comes before the first change.
        let mut guards = Guards::default();
        if let Some(guard) = &rule.when {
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
        let (mut settings, mut problem) = (Vec::new(), None);
        for (labels, _) in &judged {
            let (own, unfit) = effective(rule, overrides, labels);
            problem = problem.or(unfit);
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
        let rows = || {
            judged
                .iter()
                .filter_map(|(_, subject)| Some(&subject.as_ref()?.row))
        };
        let limits = settings.iter().flat_map(|own| own.limits.iter().flatten());
        for guard in limits
            .filter_map(|limit| limit.when.as_ref())
            .chain(&rule.when)
        {
            problem = problem.or_else(|| guards.check(guard, rows()));
        }
        let leveled = rule.settings.has_levels();
        let first_message = messages.len();
        let before = (limit > 0).then(|| self.alerts.clone());

        for ((labels, subject), settings) in judged.into_iter().zip(settings) {
            let basis = Basis::new(rule, &settings);
            let is_new = !self.alerts.contains_key(&labels);
            if is_new && !settings.enabled {
                continue;
            }
            let alert = self.alerts.entry(labels.clone()).or_insert_with(|| {
                let id = **next_id;
                **next_id = id.wrapping_add(1);
                Alert::new(id, labels.clone(), basis)
            });
            alert.not_after(time_ms);
            alert.notify_clear = settings.notify_clear;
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
                    messages.push(ending(alert, time_ms, reason));
                }
                self.alerts.remove(&labels);
                continue;
            }

            let seen = match &subject {
                _ if !leveled => ordinary(subject.is_some(), is_critical(&labels)),
                Some(subject) => guards.judge(rule, &settings, &subject.row, alert.level),
                None if settings.no_data == NoData::Clear => CALM,
                None => Seen::Nothing,
            };
            if let Some(subject) = subject {
                alert.annotations = subject.annotations;
                alert.unit.clone_from(&rule.unit);
                alert.value = Some(subject.row.value);
                alert.value_ms = Some(time_ms);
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
                if shown > Level::Clear {
                    alert.told_to = settings.notify.clone();
                }
                messages.push(Message {
                    to: shown,
                    is_sent: shown > Level::Clear || alert.notify_clear,
                    ..ending(alert, time_ms, reason)
                });
                alert.told = shown;
            }
            if !leveled && alert.level == Level::Clear && !alert.is_pending() {
                self.alerts.remove(&labels);
            }
        }
        let active = |alert: &&Alert| alert.shown() > Level::Clear || alert.is_pending();
        let count = self.alerts.values().filter(active).count();
        if let Some(before) = before
            && count > limit
        {
            messages.truncate(first_message);
            if leveled {
                self.alerts = before;
            } else {
                // As in Prometheus: a part of the alerts would look like all of them.
                self.alerts.clear();
                let told = before.values().filter(|alert| alert.told > Level::Clear);
                messages.extend(told.map(|alert| ending(alert, time_ms, Reason::Limit)));
            }
            return Err(format!(
                "the rule has {count} alerts, and its group allows {limit}"
            ));
        }
        Ok(problem)
    }
}

/// How a rule file of Prometheus says how bad an alert is.
fn is_critical(labels: &Labels) -> bool {
    labels
        .iter()
        .any(|(name, value)| name == "severity" && value == "critical")
}

fn ordinary(row: bool, is_critical: bool) -> Seen {
    Seen::Judged {
        raises: [Some(row), Some(row && is_critical)],
        stays: [row, row && is_critical],
        lacks_data: false,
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

    /// Whether the guard is true for the subject, that is not 0, or None when its data is missing. Its rows are those whose labels the subject all
    /// has. So a guard can speak of a node, and the rule of its disks. A dimension that the guard names is not compared: it is
    /// about another value of the same chart.
    fn allows(&self, query: Option<&Query>, subject: &Row) -> Option<bool> {
        let Some(query) = query else {
            return Some(true);
        };
        let names_dimension = query.names_dimension();
        let about = |row: &&Row| {
            guard_labels(row, names_dimension).all(|label| subject.labels.contains(label))
        };
        let mut rows = self.0[&query.text].iter().filter(about).peekable();
        rows.peek()?;
        let mut answer = Some(false);
        for row in rows {
            match row.value {
                value if value.is_nan() => answer = None,
                0.0 => {}
                _ => return Some(true),
            }
        }
        answer
    }

    /// A guard with a label that no alert has is never true or false, and nobody would see why.
    fn check<'a>(&self, query: &Query, subjects: impl Iterator<Item = &'a Row>) -> Option<String> {
        let names_dimension = query.names_dimension();
        let (rows, mut unknown) = (&self.0[&query.text], None);
        for subject in subjects {
            let has = |name: &str| subject.labels.iter().any(|label| label.0 == name);
            for row in rows {
                let mut labels = guard_labels(row, names_dimension);
                unknown = Some(&*labels.find(|label| !has(&label.0))?.0);
            }
        }
        unknown.map(|name| {
            format!("when: its rows have the label {name}, which those of expr do not have, so it is about none of them")
        })
    }

    /// `level`: what the alert has now.
    fn judge(&self, rule: &Rule, settings: &Settings, row: &Row, level: Level) -> Seen {
        let missing_is_well = settings.no_data == NoData::Clear;
        let allows =
            |guard: Option<&Query>| self.allows(guard, row).or(missing_is_well.then_some(false));
        let rule_allows = allows(rule.when.as_ref());
        if rule_allows == Some(false) || row.value.is_nan() && missing_is_well {
            return CALM;
        }
        if row.value.is_nan() {
            return Seen::Nothing;
        }
        let (mut raises, mut stays) = ([Some(false); 2], [false; 2]);
        let mut lacks_data = false;
        for (index, limit) in settings.limits.iter().enumerate() {
            let Some(limit) = limit else {
                continue;
            };
            let allowed = allows(limit.when.as_ref());
            if limit.raises(row.value) {
                raises[index] = allowed;
            }
            stays[index] = limit.stays(row.value) && allowed != Some(false);
            // A value that is well is well with any guard.
            let matters = raises[index] != Some(false) || stays[index] && RAISED[index] <= level;
            if matters && rule_allows.is_none() {
                return Seen::Nothing;
            }
            lacks_data |= matters && allowed.is_none();
        }
        Seen::Judged {
            raises,
            stays,
            lacks_data,
        }
    }
}

fn guard_labels(row: &Row, names_dimension: bool) -> impl Iterator<Item = &(String, String)> {
    row.labels.iter().filter(move |label| {
        !is_reserved(&label.0) && !(names_dimension && DIMENSION.contains(&&*label.0))
    })
}

impl Alert {
    fn new(id: u32, labels: Labels, judged_by: Basis) -> Self {
        Self {
            id,
            labels,
            annotations: Labels::new(),
            unit: String::new(),
            value: None,
            value_ms: None,
            level: Level::Clear,
            no_data_level: Level::Clear,
            no_data_since_ms: None,
            since_ms: [None; 2],
            raised_ms: None,
            calm_since_ms: None,
            told: Level::Clear,
            told_to: None,
            notify_clear: true,
            judged_by,
        }
    }

    /// Brings times that are still to come back to now: the clock was set back.
    fn not_after(&mut self, time_ms: i64) {
        let [warning, critical] = &mut self.since_ms;
        let rest = [&mut self.no_data_since_ms, &mut self.raised_ms];
        for time in [warning, critical, &mut self.calm_since_ms]
            .into_iter()
            .chain(rest)
        {
            *time = time.map(|time| time.min(time_ms));
        }
    }

    /// For what waits, as Prometheus does when it starts: at least ten minutes are left, or all of a shorter `for`.
    fn after_outage(&mut self, last_ms: i64, time_ms: i64, hold_ms: i64) {
        let off_ms = time_ms - last_ms;
        for (index, since) in self.since_ms.iter_mut().enumerate() {
            let Some(start) = since.filter(|_| RAISED[index] > self.level) else {
                continue;
            };
            let left_ms = hold_ms - (last_ms - start);
            *since = if off_ms > OUTAGE_MS || hold_ms < GRACE_MS {
                None
            } else if left_ms < GRACE_MS {
                Some(time_ms + GRACE_MS - hold_ms)
            } else {
                Some(start + off_ms)
            };
        }
        self.calm_since_ms = None;
        let missing_ms = self.no_data_since_ms;
        let raised = self.no_data_level > Level::Clear;
        self.no_data_since_ms = missing_ms.filter(|_| raised).map(|since| since + off_ms);
    }

    /// The rule is another one now: a level stays only if the value would raise it, as far as is known. True when that lowers the level.
    fn judge_again(&mut self, seen: &Seen) -> bool {
        let Seen::Judged { raises, .. } = seen else {
            return false;
        };
        let before = self.level;
        self.level = highest(|index| raises[index] != Some(false) && RAISED[index] <= before);
        self.calm_since_ms = None;
        for (index, start) in self.since_ms.iter_mut().enumerate() {
            if RAISED[index] > self.level {
                *start = None;
            }
        }
        self.level < before
    }

    /// True when a raised alert has to wait again, because the rule has a longer `for` now.
    fn step(&mut self, seen: &Seen, settings: &Settings, leveled: bool, time_ms: i64) -> bool {
        let waits = self.next_level(seen, settings, leveled, time_ms);
        match self.shown() {
            Level::Clear => self.raised_ms = None,
            _ => _ = self.raised_ms.get_or_insert(time_ms),
        }
        waits
    }

    fn next_level(
        &mut self,
        seen: &Seen,
        settings: &Settings,
        leveled: bool,
        time_ms: i64,
    ) -> bool {
        let lacks_data = match seen {
            Seen::Judged { lacks_data, .. } => *lacks_data,
            Seen::Nothing => true,
        };
        let since = lacks_data.then(|| self.no_data_since_ms.unwrap_or(time_ms));
        self.no_data_since_ms = since;
        self.no_data_level = match (&settings.no_data, since) {
            (NoData::Raise(after), Some(since)) => {
                highest(|index| after[index].is_some_and(|after| time_ms - since >= after))
            }
            _ => Level::Clear,
        };
        let Seen::Judged { raises, stays, .. } = seen else {
            // The level is frozen, and what was being counted starts again with the data.
            self.calm_since_ms = None;
            for (index, start) in self.since_ms.iter_mut().enumerate() {
                if RAISED[index] > self.level {
                    *start = None;
                }
            }
            return false;
        };
        let raises = raises.map(|raises| raises == Some(true));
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
        waits
    }
}

fn highest(holds: impl Fn(usize) -> bool) -> Level {
    let index = (0..RAISED.len()).rev().find(|index| holds(*index));
    index.map_or(Level::Clear, |index| RAISED[index])
}
