// SPDX-License-Identifier: GPL-3.0-or-later
//! Plays a trace on the engine. What C recorded in a pass is the answer to what the engine asks, and what it has to do.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::{Report, bytes, double, number, same, text, uuid};
use crate::definition::{Definition, Item, alert_name};
use crate::engine::{
    Alert, Answer, Chart, ChartId, Collection, Engine, Event, Handle, Made, Message, Node, Outbox,
    Part, Reading, Reminder, Resolved, Rules, Shared, Status, Unsent,
};
use crate::expression::Error;
use crate::pattern::{Label, Pattern};
use crate::silencers::{Selector, Silence, Silencers};

/// Flags of an entry, as `HEALTH_ENTRY_FLAGS` in C.
const PROCESSED: u64 = 1;
const UPDATED: u64 = 1 << 1;
const EXEC_RUN: u64 = 1 << 2;
const SILENCED: u64 = 1 << 4;
const REPEATING: u64 = 1 << 7;
const NO_CLEAR_NOTIFICATION: u64 = 1 << 31;

/// The kinds of records that say nothing of the engine: what the Agent shows and sends, and the alerts of `alerts.d`.
const OTHER_KINDS: [&str; 12] = [
    "settings",
    "rule",
    "counts",
    "alerts",
    "get",
    "promql",
    "alert_rule",
    "alert_rule_message",
    "alert_rule_problem",
    "cloud",
    "cloud_node",
    "cloud_version",
];

/// What the Agent notes of its own work: the script failed or runs, the entry is in the database or on its way to Cloud.
const OF_THE_AGENT: u64 = 1 << 3 | 1 << 6 | 1 << 28 | 1 << 29;

/// The kinds of records that belong to what the engine does at one time.
const KINDS: [&str; 9] = [
    "begin",
    "loaded",
    "entry",
    "lookup",
    "var",
    "eval",
    "last_notified",
    "notify",
    "message",
];

pub(super) struct Replay {
    engine: Engine,
    node: Recorded,
    /// Read from the files since they were last used.
    definitions: Vec<Definition>,
    /// Those of `used` that the alerts are made from.
    in_use: Rules,
    /// All rules in use, and the names of the alerts that a user switched off.
    used: Vec<Definition>,
    switched_off: BTreeSet<Vec<u8>>,
    /// C has begun with the node.
    is_running: bool,
    /// The machine was suspended before this pass.
    resumed: bool,
    /// There are no evaluations for some time after that.
    paused_until: i64,
    /// The charts to look at again, and whether their alerts are made again.
    changed: Vec<(ChartId, bool)>,
    /// All that C wrote about each alert.
    states: BTreeMap<u64, Map<String, Value>>,
    /// The line of the last state that is not compared yet.
    open_state: Option<usize>,
    /// The trace has its last record.
    is_ended: bool,
}

/// The node as the trace shows it.
struct Recorded {
    settings: Value,
    host: Vec<u8>,
    labels: Vec<Label>,
    now: i64,
    /// By their numbers.
    charts: Vec<Series>,
    contexts: HashMap<Vec<u8>, Vec<ChartId>>,
    variables: HashMap<Vec<u8>, f64>,
    /// By their kind, with their lines.
    records: HashMap<&'static str, VecDeque<(usize, Value)>>,
    /// By the identity of a rule: `exec` and `to`.
    /// Of each rule that was ever used, at its number: its hash, `exec` and `to`.
    sources: Vec<([u8; 16], [Vec<u8>; 2])>,
    /// By the number of the entry: what its message says of the rule and the chart.
    entries: HashMap<u32, Texts>,
    /// What the log has to have of each entry at the end, by its number.
    history: BTreeMap<u32, Kept>,
    /// The engine knows all entries from this number on. Those before it are of an earlier run, which loads only some.
    known_from: u32,
    report: Report,
}

/// An entry of the log.
struct Kept {
    alert: u32,
    status: Value,
    when: i64,
    delay_until: i64,
    /// Of this run, not of the one before.
    is_new: bool,
    is_repetition: bool,
    flags: u64,
    sent: Option<i64>,
    replaced_by: Option<u32>,
    /// The Agent does not have it in memory any more, so the next one of the alert does not replace it.
    is_forgotten: bool,
}

/// Seconds that the Agent remembers the end of an alert.
const REMEMBERED: i64 = 86_400;

struct Series {
    id: Vec<u8>,
    name: Vec<u8>,
    context: Vec<u8>,
    family: Vec<u8>,
    every: i32,
    labels: Vec<Label>,
    dimensions: Vec<[Vec<u8>; 2]>,
    variables: HashMap<Vec<u8>, f64>,
    labels_version: u32,
    is_freed: bool,
    /// The last record `data`.
    data: Value,
}

struct Texts {
    exec: Value,
    recipient: Value,
    summary: Value,
    info: Value,
}

impl Replay {
    pub(super) fn new(settings: Value) -> Self {
        let mut engine = Engine::default();
        engine.silencers = Arc::new(silencers(&settings["silencers"]));
        let is_restart = !settings["restart"].is_null();
        let known_from = if is_restart { u32::MAX } else { 0 };
        Self {
            engine,
            node: Recorded {
                settings,
                host: Vec::new(),
                labels: Vec::new(),
                now: 0,
                charts: Vec::new(),
                contexts: HashMap::new(),
                variables: HashMap::new(),
                records: HashMap::new(),
                sources: Vec::new(),
                entries: HashMap::new(),
                history: BTreeMap::new(),
                known_from,
                report: Report::default(),
            },
            definitions: Vec::new(),
            in_use: Rules::default(),
            used: Vec::new(),
            switched_off: BTreeSet::new(),
            is_running: false,
            resumed: false,
            paused_until: 0,
            changed: Vec::new(),
            states: BTreeMap::new(),
            open_state: None,
            is_ended: false,
        }
    }

    pub(super) fn add_definitions(&mut self, items: &[Item]) {
        let rules = items.iter().filter_map(|item| match item {
            Item::Rule(rule) => Some(&**rule),
            Item::Problem(_) => None,
        });
        let valid = rules.filter(|rule| rule.validate().is_ok());
        self.definitions.extend(valid.cloned());
    }

    pub(super) fn into_report(mut self) -> Report {
        // after a difference the rest was not played
        if self.node.report.differences.is_empty() {
            if !self.is_ended {
                self.node.differ(0, "the trace has no end".into());
            }
            if let Some(line) = self.open_state {
                self.node
                    .differ(line, "a state that no pass is compared with".into());
            }
            self.node.finish(0);
            let kept = std::mem::take(&mut self.node.history);
            for (entry, _) in kept.iter().filter(|(_, kept)| kept.is_new) {
                self.node
                    .differ(0, format!("entry {entry} is not in the log at the end"));
            }
        }
        self.node.report
    }

    /// `false` if the engines went apart: later differences would only follow from the first ones.
    pub(super) fn play(&mut self, line: usize, record: Value) -> bool {
        let kind = record["r"].as_str().expect("the kind of a record");
        if let Some(kind) = KINDS.into_iter().find(|known| *known == kind) {
            let records = self.node.records.entry(kind).or_default();
            records.push_back((line, record));
            return true;
        }
        match kind {
            "host" => {
                self.node.host = member(&record, "name");
                self.node.labels = labels(&record);
            }
            "chart" => self.node.set_chart(&record),
            "context" => {
                let charts = record["charts"].as_array().expect("numbers").iter();
                let charts = charts.map(|c| ChartId(c.as_u64().expect("a number")));
                let name = member(&record, "name");
                self.node.contexts.insert(name, charts.collect());
            }
            "changed" => {
                let is_labels = !record["labels"].is_null();
                let chart = ChartId(integer(&record, "c") as u64);
                self.changed.push((chart, is_labels));
            }
            "freed" => {
                self.node.now = integer(&record, "now");
                let chart = integer(&record, "c") as u64;
                self.node.charts[chart as usize].is_freed = true;
                self.engine.detach_chart(ChartId(chart), &mut self.node);
                self.node.finish(line);
            }
            "disconnected" => {
                self.node.now = integer(&record, "now");
                self.engine.detach_all(&mut self.node);
                self.node.finish(line);
            }
            "switched" => self.switch(line, &record),
            "setvar" => self.node.set_variable(&record),
            "silence" => {
                let query = record["query"].as_str().expect("a query");
                command(Arc::make_mut(&mut self.engine.silencers), query);
            }
            "data" => {
                let chart = integer(&record, "c") as usize;
                self.node.charts[chart].data = record;
            }
            "reload" => self.node.now = integer(&record, "now"),
            "rules" => self.use_rules(line),
            "pass" => {
                self.node.now = integer(&record, "now");
                self.resumed = !record["resumed"].is_null();
            }
            "state" => {
                let state = self.states.entry(integer(&record, "a") as u64);
                let members = record.as_object().expect("an object").clone();
                state.or_default().extend(members);
                self.open_state = Some(line);
            }
            "saved" => self.node.compare_saved(line, &record),
            "end" => self.is_ended = true,
            "gone" => {
                self.states.remove(&(integer(&record, "a") as u64));
            }
            "sleep" => self.run(line, &record),
            other if OTHER_KINDS.contains(&other) => {}
            other => self.node.differ(line, format!("unknown record: {other}")),
        }
        self.node.report.differences.is_empty()
    }

    fn rules_in_use(&self) -> Rules {
        let enabled = member(&self.node.settings, "enabled_alarms");
        let mut rules = Rules::new(Pattern::new(&enabled));
        let first = self.node.sources.len() - self.used.len();
        for (number, definition) in (first..).zip(&self.used) {
            let mut rule = definition.rule.clone();
            rule.enabled &= !self.switched_off.contains(&rule.name);
            rules.add(number, rule);
        }
        rules
    }

    /// A user switched an alert on or off.
    fn switch(&mut self, line: usize, record: &Value) {
        self.node.now = integer(record, "now");
        let name = member(record, "alert");
        let is_changed = match record["on"].as_u64() {
            Some(0) => self.switched_off.insert(name.clone()),
            Some(_) => self.switched_off.remove(&name),
            None => false,
        };
        if is_changed {
            self.in_use = self.rules_in_use();
            if self.is_running {
                self.engine.detach_name(&name, &mut self.node);
                self.attach_all(Some(&name));
            }
        }
        self.node.finish(line);
    }

    fn use_rules(&mut self, line: usize) {
        self.used = std::mem::take(&mut self.definitions);
        for definition in &self.used {
            let script = [&definition.exec, &definition.recipient].map(Clone::clone);
            self.node.sources.push((definition.hash(), script));
        }
        // in an Agent, DynCfg then switches off again what the user switched off
        self.switched_off.clear();
        self.in_use = self.rules_in_use();
        if self.is_running {
            self.engine.detach_all(&mut self.node);
            self.attach_all(None);
            self.node.finish(line);
        }
    }

    fn attach_all(&mut self, name: Option<&[u8]>) {
        for chart in 0..self.node.charts.len() {
            if !self.node.charts[chart].is_freed {
                self.attach(ChartId(chart as u64), name);
            }
        }
    }

    fn attach(&mut self, chart: ChartId, name: Option<&[u8]>) {
        let matching = self.in_use.matching(name, chart, &self.node);
        for rule in self.engine.missing(chart, matching) {
            self.engine.attach(chart, &rule, &mut self.node);
        }
    }

    /// The end of a pass: everything that C did in it is known.
    fn run(&mut self, line: usize, record: &Value) {
        if self.node.records.remove("begin").is_some() {
            self.is_running = true;
            // the newest is the first in the trace
            let loaded = self.node.records.remove("loaded").unwrap_or_default();
            for (_, entry) in loaded.into_iter().rev() {
                self.node.history.insert(
                    integer(&entry, "e") as u32,
                    Kept {
                        alert: integer(&entry, "a") as u32,
                        status: entry["to"].clone(),
                        when: integer(&entry, "when"),
                        delay_until: integer(&entry, "delay_until"),
                        is_new: false,
                        is_repetition: false,
                        flags: 0,
                        sent: None,
                        replaced_by: None,
                        is_forgotten: false,
                    },
                );
                if integer(&entry, "flags") as u64 & (PROCESSED | UPDATED) == 0
                    && entry["to"] == "REMOVED"
                {
                    let (alert, entry_number) = (integer(&entry, "a"), integer(&entry, "e"));
                    let due = integer(&entry, "delay_until");
                    self.engine.restore(alert as u32, entry_number as u32, due);
                }
            }
            self.attach_all(None);
        }

        let now = self.node.now;
        let longest = now + integer(&self.node.settings, "run_at_least_every");
        let mut next = longest;
        if self.is_running {
            for (chart, is_labels) in std::mem::take(&mut self.changed) {
                if is_labels {
                    self.engine.detach_chart(chart, &mut self.node);
                }
                self.attach(chart, None);
            }
            if self.resumed {
                let pause = integer(&self.node.settings, "postpone_after_suspend");
                self.paused_until = now + pause;
            }
            if now >= self.paused_until {
                // a clock that is set back does not bring the pause back
                self.paused_until = 0;
                let pass = self.engine.run(now, &mut self.node);
                let pass = pass.expect("nothing ends it");
                pass.notify(&mut self.node);
                for kept in self.node.history.values_mut() {
                    kept.is_forgotten |= kept.status == "REMOVED" && kept.when + REMEMBERED < now;
                }
                next = pass.next.map_or(longest, |next| next.min(longest));
            }
        }
        let mine = json!({"until": next});
        self.node.compare(line, record, &mine);
        self.compare_states(line);
        self.node.finish(line);
    }

    fn compare_states(&mut self, line: usize) {
        self.open_state = None;
        self.node.report.compared += self.states.len();
        let mut ours: BTreeMap<u64, Value> = self
            .engine
            .alerts()
            .map(|alert| (alert.id.into(), state(alert)))
            .collect();
        for (alert, c) in &self.states {
            match ours.remove(alert) {
                Some(ours) => self
                    .node
                    .compare_members(line, &Value::Object(c.clone()), &ours),
                None => self
                    .node
                    .differ(line, format!("alert {alert} is only in C")),
            }
        }
        for alert in ours.keys() {
            self.node
                .differ(line, format!("alert {alert} is only in Rust"));
        }
    }
}

impl Recorded {
    fn set_chart(&mut self, record: &Value) {
        let pair =
            |dimension: &Value| [0, 1].map(|i| bytes(dimension[i].as_str().expect("a name")));
        let mut chart = Series {
            id: member(record, "id"),
            name: member(record, "name"),
            context: member(record, "context"),
            family: member(record, "family"),
            every: integer(record, "every") as i32,
            labels: labels(record),
            dimensions: record["dims"]
                .as_array()
                .expect("dimensions")
                .iter()
                .map(pair)
                .collect(),
            variables: HashMap::new(),
            labels_version: integer(record, "labels_version") as u32,
            is_freed: false,
            data: Value::Null,
        };
        let place = integer(record, "c") as usize;
        let Some(old) = self.charts.get_mut(place) else {
            self.charts.push(chart);
            return;
        };
        chart.variables = std::mem::take(&mut old.variables);
        chart.data = std::mem::take(&mut old.data);
        *old = chart;
    }

    fn set_variable(&mut self, record: &Value) {
        let variables = match record["c"].as_u64() {
            Some(chart) => &mut self.charts[chart as usize].variables,
            None => &mut self.variables,
        };
        variables.insert(alert_name(&member(record, "name")), number(&record["v"]));
    }

    fn series(&self, chart: ChartId) -> &Series {
        &self.charts[chart.0 as usize]
    }

    fn differ(&mut self, line: usize, what: String) {
        self.report.differences.push(format!("line {line}: {what}"));
    }

    fn compare(&mut self, line: usize, c: &Value, ours: &Value) {
        self.report.compared += 1;
        self.compare_members(line, c, ours);
    }

    /// Members of C that the engine does not decide are not in `ours`.
    fn compare_members(&mut self, line: usize, c: &Value, ours: &Value) {
        for (key, ours) in ours.as_object().expect("an object") {
            if !same(&c[key], ours) {
                self.differ(line, format!("{key}: C {}, Rust {ours}; in C: {c}", c[key]));
            }
        }
    }

    /// What C did when the engine does the same. `None` if C did not.
    fn next(&mut self, kind: &str, ours: &Value) -> Option<Value> {
        let next = self
            .records
            .get_mut(kind)
            .and_then(|records| records.pop_front());
        if let Some((line, c)) = next {
            self.compare(line, &c, ours);
            Some(c)
        } else {
            self.differ(0, format!("{kind}: only in Rust, at {}: {ours}", self.now));
            None
        }
    }

    /// Nothing that C did is left.
    fn finish(&mut self, line: usize) {
        for kind in KINDS {
            for (at, c) in self.records.remove(kind).unwrap_or_default() {
                self.differ(line, format!("{kind}: only in C, line {at}: {c}"));
            }
        }
    }

    /// What the database has of an entry at the end.
    fn compare_saved(&mut self, line: usize, c: &Value) {
        let entry = integer(c, "e") as u32;
        let Some(kept) = self.history.get(&entry) else {
            if entry >= self.known_from {
                self.differ(line, format!("an entry that is only in C: {c}"));
            }
            return;
        };
        let mut ours = json!({
            "a": kept.alert,
            "status": kept.status,
            "when": kept.when,
            "delay_until": kept.delay_until,
        });
        let mut c = c.clone();
        if kept.is_new {
            ours["sent"] = kept.sent.unwrap_or(0).into();
            let is_repetition = i64::from(kept.is_repetition);
            ours["last_repeat"] = (is_repetition * kept.when).into();
            let more = [
                (kept.replaced_by.is_some(), UPDATED),
                (kept.sent.is_some(), EXEC_RUN),
            ];
            let more = more.iter().filter(|(on, _)| *on).map(|(_, flag)| flag);
            ours["flags"] = (kept.flags | more.sum::<u64>()).into();
            c["flags"] = (integer(&c, "flags") as u64 & !OF_THE_AGENT).into();
        }
        if let Some(next) = kept.replaced_by {
            ours["replaced_by"] = next.into();
        }
        self.compare(line, &c, &ours);
        self.history.remove(&entry);
    }

    /// The entry takes the place of the last one of its alert, unless it is a repetition.
    fn keep(&mut self, entry: u32, kept: Kept) {
        let mut before = self.history.values_mut().rev();
        let is_before = |before: &&mut Kept| before.alert == kept.alert && !before.is_repetition;
        if !kept.is_repetition
            && let Some(before) = before.find(is_before).filter(|before| !before.is_forgotten)
        {
            before.replaced_by = Some(entry);
        }
        let last = self.history.last_key_value();
        if last.is_none_or(|(_, last)| !last.is_new) {
            self.known_from = self.known_from.min(entry);
        }
        self.history.insert(entry, kept);
    }

    fn setting(&self, own: &[u8], key: &str) -> Value {
        if own.is_empty() {
            self.settings[key].clone()
        } else {
            text(own)
        }
    }
}

impl Node for Recorded {
    fn clock(&mut self) -> i64 {
        self.now
    }

    fn goes_on(&self) -> bool {
        true
    }

    fn chart(&self, chart: ChartId) -> Chart {
        let chart = self.series(chart);
        Chart {
            id: chart.id[..].into(),
            name: chart.name[..].into(),
            context: chart.context[..].into(),
            family: chart.family[..].into(),
        }
    }

    fn labels(&self, chart: ChartId) -> Vec<Label> {
        self.series(chart).labels.clone()
    }

    fn host(&self) -> Vec<u8> {
        self.host.clone()
    }

    fn host_labels(&self) -> Vec<Label> {
        self.labels.clone()
    }

    fn common_labels(&self, a: ChartId, b: ChartId) -> usize {
        let b = &self.series(b).labels;
        let common = self.series(a).labels.iter().filter(|a| b.contains(a));
        common.count()
    }

    fn collection(&self, chart: ChartId) -> Collection {
        let chart = self.series(chart);
        let data = &chart.data;
        Collection {
            every: chart.every,
            labels_version: chart.labels_version,
            last: integer(data, "collected"),
            samples: integer(data, "collections") as u64,
            obsolete: !data["obsolete"].is_null(),
        }
    }

    fn stored(&self, chart: ChartId) -> (i64, i64) {
        let data = &self.series(chart).data;
        (integer(data, "first"), integer(data, "last"))
    }

    fn dimension(&self, chart: ChartId, name: &[u8], reading: Reading) -> Option<f64> {
        let chart = self.series(chart);
        let mut dimensions = chart.dimensions.iter();
        let place = dimensions.position(|names| names.iter().any(|own| own == name))?;
        let column = match reading {
            Reading::Stored => 0,
            Reading::Collected => 1,
            Reading::CollectedAt => 2,
        };
        Some(number(&chart.data["dims"][place][column]))
    }

    fn chart_variable(&self, chart: ChartId, name: &[u8]) -> Option<f64> {
        self.series(chart).variables.get(name).copied()
    }

    fn node_variable(&self, name: &[u8]) -> Option<f64> {
        self.variables.get(name).copied()
    }

    fn charts_of(&self, name: &[u8], visit: &mut dyn FnMut(ChartId)) {
        let charts = (0..).map(ChartId).zip(&self.charts);
        let same_id = charts.filter(|(_, chart)| {
            chart.id == name && !chart.is_freed && chart.data["obsolete"].is_null()
        });
        // the record of a context without charts is an old one
        let of_context = self.contexts.get(name).into_iter().flatten().copied();
        let of_context = of_context.filter(|chart| {
            let chart = self.series(*chart);
            chart.context == name && !chart.is_freed
        });
        same_id.map(|(id, _)| id).chain(of_context).for_each(visit);
    }

    fn query(&mut self, alert: Handle, _chart: ChartId) -> Answer {
        let Some(c) = self.next("lookup", &json!({"a": alert.0})) else {
            return Answer {
                value: None,
                empty: true,
                after: 0,
                before: 0,
            };
        };
        Answer {
            value: c["code"].is_null().then(|| number(&c["v"])),
            empty: !c["null"].is_null(),
            after: integer(&c, "after"),
            before: integer(&c, "before"),
        }
    }

    /// The transition of the new alert is the next one that C recorded.
    fn make(&mut self, _chart: ChartId, _rule: &Shared) -> Option<Made> {
        let entry = self.records.get("entry").and_then(VecDeque::front);
        let number = |key| entry.map_or(0, |(_, entry)| integer(entry, key) as u32);
        let alert = number("a");
        Some(Made {
            handle: Handle(alert.into()),
            alert,
            next_event: number("event"),
        })
    }

    fn record(&mut self, event: &Event<'_>) -> u32 {
        let flags = [
            (event.silenced, SILENCED),
            (event.repeating, REPEATING),
            (event.no_clear, NO_CLEAR_NOTIFICATION),
        ];
        let flags = flags.iter().filter(|(on, _)| *on).map(|(_, flag)| flag);
        let flags = flags.sum::<u64>();
        let mut ours = json!({
            "a": event.alert,
            "event": event.number,
            "when": event.time,
            "from": status_name(event.old_status),
            "to": status_name(event.status),
            "old": double(event.old_value),
            "new": double(event.value),
            "delay": event.delay,
            "delay_until": event.time + i64::from(event.delay),
            "duration": event.duration,
            "raised_for": event.raised_for,
            "flags": flags,
        });
        let is_before = |kept: &&Kept| kept.alert == event.alert && !kept.is_repetition;
        if !event.repetition {
            let before = self.history.iter().rev().find(|(_, kept)| is_before(kept));
            let before = before.filter(|(_, kept)| !kept.is_forgotten);
            ours["replaces"] = before.map(|(entry, _)| *entry).into();
        }
        // the first number comes from the Agent
        if let Some((last, _)) = self
            .history
            .last_key_value()
            .filter(|(_, kept)| kept.is_new)
        {
            ours["e"] = (last + 1).into();
        }
        if event.old_status == Status::Removed {
            ours["name"] = text(&event.rule.name);
            ours["chart"] = text(&self.series(event.chart).id);
            ours["hash"] = uuid(self.sources[event.rule_number].0).into();
        }
        let c = self.next("entry", &ours);
        let entry = c.map_or(u32::MAX, |c| integer(&c, "e") as u32);

        let has_summary = self.settings["use_summary"] == 1 && !event.summary.is_empty();
        let (_, [exec, recipient]) = &self.sources[event.rule_number];
        let texts = Texts {
            exec: self.setting(exec, "exec"),
            recipient: self.setting(recipient, "recipient"),
            summary: text(if has_summary {
                event.summary
            } else {
                &event.rule.name
            }),
            info: text(event.info),
        };
        self.entries.insert(entry, texts);
        self.keep(
            entry,
            Kept {
                alert: event.alert,
                status: status_name(event.status).into(),
                when: event.time,
                delay_until: event.time + i64::from(event.delay),
                is_new: true,
                is_repetition: event.repetition,
                flags,
                sent: None,
                replaced_by: None,
                is_forgotten: false,
            },
        );
        entry
    }

    fn resolved(&mut self, alert: Handle, name: &[u8], value: Option<Resolved>) {
        self.next(
            "var",
            &json!({
                "a": alert.0,
                "name": text(name),
                "v": value.map(|resolved| double(resolved.value)),
                "from": value.map(|resolved| resolved.source),
                "c": value.map(|resolved| resolved.chart.0),
            }),
        );
    }

    fn evaluated(&mut self, alert: Handle, part: Part, result: Result<f64, Error>, log: &[u8]) {
        let part = match part {
            Part::Calculation => "calc",
            Part::Warning => "warn",
            Part::Critical => "crit",
        };
        self.next(
            "eval",
            &json!({
                "a": alert.0,
                "x": part,
                "v": result.ok().map(double),
                "error": result.is_err().then(|| text(log)),
            }),
        );
    }
}

impl Outbox for Recorded {
    fn goes_on(&self) -> bool {
        true
    }

    fn has(&self, _reminder: &Reminder) -> bool {
        true
    }

    fn last_sent(&mut self, _alert: u32, entry: u32) -> Option<Status> {
        let c = self.next("last_notified", &json!({"e": entry}))?;
        let status = c["status"].as_str()?;
        Some(status_of(status))
    }

    fn not_sent(&mut self, entry: u32, why: Unsent) {
        let outcome = match why {
            Unsent::InternalStatus => "internal status",
            Unsent::NoClearNotification => "no-clear-notification",
            Unsent::SameAsLastSent => "same as the last one sent",
            Unsent::NothingToClear => "clear, and nothing sent before",
            Unsent::Silenced => "silenced",
        };
        self.next("notify", &json!({"e": entry, "outcome": outcome}));
        if let Some(kept) = self.history.get_mut(&entry) {
            kept.flags |= PROCESSED;
        }
    }

    fn send(&mut self, message: &Message<'_>) {
        // whether the script takes arguments of this length is not the matter of the engine: then C has the message too
        let too_long = "an argument of the command is too long";
        let c = self.records.get("notify").and_then(VecDeque::front);
        let outcome = match c.is_some_and(|(_, c)| c["outcome"] == too_long) {
            true => too_long,
            false => "sent",
        };
        self.next("notify", &json!({"e": message.entry, "outcome": outcome}));
        if let Some(kept) = self.history.get_mut(&message.entry) {
            kept.flags |= PROCESSED;
            kept.sent = Some(self.now);
        }
        let mut ours = json!({
            "e": message.entry,
            "expression": text(message.expression),
            "error": text(message.log),
            "raised_for": message.raised_for,
            "warning_count": message.warnings.count,
            "critical_count": message.criticals.count,
            "warnings": text(&message.warnings.list),
            "criticals": text(&message.criticals.list),
        });
        if let Some(texts) = self.entries.get(&message.entry) {
            ours["exec"] = texts.exec.clone();
            ours["to"] = texts.recipient.clone();
            ours["summary"] = texts.summary.clone();
            ours["info"] = texts.info.clone();
        }
        self.next("message", &ours);
    }
}

/// As in the record `state`.
fn state(alert: &Alert) -> Value {
    json!({
        "status": status_name(alert.status),
        "old_status": status_name(alert.old_status),
        "value": double(alert.value),
        "old_value": double(alert.old_value),
        "change_value": double(alert.changed_value),
        "change": alert.changed,
        "updated": alert.updated,
        "next": alert.next,
        "after": alert.after,
        "before": alert.before,
        "delay_until": alert.delay_until,
        "delay_up": alert.delay_up,
        "delay_down": alert.delay_down,
        "delay_last": alert.last_delay,
        "last_repeat": alert.last_repeat,
        "repeats": alert.repeats,
        "flags": alert.flags.0,
        "summary": text(alert.summary()),
        "info": text(alert.info()),
    })
}

fn status_of(name: &str) -> Status {
    let all = [
        Status::Removed,
        Status::Undefined,
        Status::Uninitialized,
        Status::Clear,
        Status::Warning,
        Status::Critical,
    ];
    all.into_iter()
        .find(|status| status_name(*status) == name)
        .expect("a status")
}

fn status_name(status: Status) -> &'static str {
    match status {
        Status::Removed => "REMOVED",
        Status::Undefined => "UNDEFINED",
        Status::Uninitialized => "UNINITIALIZED",
        Status::Clear => "CLEAR",
        Status::Warning => "WARNING",
        Status::Critical => "CRITICAL",
    }
}

/// 0 if there is none.
fn integer(record: &Value, key: &str) -> i64 {
    record[key].as_i64().unwrap_or(0)
}

fn member(record: &Value, key: &str) -> Vec<u8> {
    bytes(record[key].as_str().unwrap_or_default())
}

fn labels(record: &Value) -> Vec<Label> {
    let labels = record["labels"].as_object().expect("labels");
    let value = |value: &Value| bytes(value.as_str().expect("the value of a label"));
    labels
        .iter()
        .map(|(name, text)| (bytes(name), value(text)))
        .collect()
}

/// As the Agent writes them to its file.
fn silencers(record: &Value) -> Silencers {
    let mut silencers = Silencers {
        all: record["all"] == true,
        kind: match record["type"].as_str() {
            Some("SILENCE") => Silence::Notifications,
            Some("DISABLE") => Silence::Alerts,
            _ => Silence::None,
        },
        selectors: Vec::new(),
    };
    for record in record["silencers"].as_array().into_iter().flatten() {
        let mut selector = Selector::default();
        for (key, value) in record.as_object().expect("a selector") {
            select(&mut selector, key, value.as_str().expect("a pattern"));
        }
        silencers.selectors.push(selector);
    }
    silencers
}

/// `false` if the key is none of a selector.
fn select(selector: &mut Selector, key: &str, value: &str) -> bool {
    let pattern = match key.to_ascii_lowercase().as_str() {
        "alarm" => &mut selector.alerts,
        "chart" => &mut selector.charts,
        "context" => &mut selector.contexts,
        "hosts" => &mut selector.hosts,
        // makes a selector without a pattern
        "template" => return true,
        _ => return false,
    };
    *pattern = Pattern::new(&bytes(value));
    true
}

/// A call of `/api/v1/manage/health`.
fn command(silencers: &mut Silencers, query: &str) {
    let mut selector = Selector::default();
    let mut is_selector = false;
    let pairs = query.split('&').filter_map(|pair| pair.split_once('='));
    for (key, value) in pairs.filter(|(key, value)| !key.is_empty() && !value.is_empty()) {
        if key != "cmd" {
            is_selector |= select(&mut selector, key, value);
            continue;
        }
        match value {
            "SILENCE ALL" => (silencers.all, silencers.kind) = (true, Silence::Notifications),
            "DISABLE ALL" => (silencers.all, silencers.kind) = (true, Silence::Alerts),
            "SILENCE" => silencers.kind = Silence::Notifications,
            "DISABLE" => silencers.kind = Silence::Alerts,
            "RESET" => *silencers = Silencers::default(),
            _ => {}
        }
    }
    if is_selector {
        silencers.selectors.push(selector);
    }
}
