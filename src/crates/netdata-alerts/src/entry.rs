// SPDX-License-Identifier: GPL-3.0-or-later
//! The one engine of the Agent, and what the Agent gives it.
use crate::{
    files::Files,
    interface as c,
    nodes::{Node, Nodes},
    place::{self, Chart, LOOK_BACK, Place},
};
use netdata_agent::Agent;
use netdata_alert_rules::{
    engine::{Alert, Data, Engine, Message, Reason, Saved},
    file::Rule,
    query::{Labels, Query, Row},
    settings::Level,
};
use netdata_promql::Settings;
use netdata_promql_engine::{EngineOptions, storage::Control};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    rc::Rc,
    sync::{Mutex, MutexGuard, PoisonError, atomic::AtomicBool},
    time::{Duration, Instant},
};

/// As in Prometheus, for a group without an interval.
const DEFAULT_INTERVAL_MS: i64 = 60_000;
/// The longest time of one query. All rules wait for it.
const QUERY_TIME: Duration = Duration::from_secs(30);

static ALERTS: Mutex<Option<Alerts>> = Mutex::new(None);

struct Alerts {
    settings: Settings,
    files: Files,
    engine: Engine,
    /// The rules that do not run, because an alert of `health.d` has their name.
    refused: BTreeSet<String>,
    /// What is known of each alert besides its state, by its number.
    shown: HashMap<u32, Shown>,
    /// The problems of the rules, as they were told.
    problems: BTreeSet<String>,
}

/// How an alert is shown, and its last change.
struct Shown {
    place: Place,
    changed_ms: Option<i64>,
    value: Option<f64>,
}

fn lock() -> MutexGuard<'static, Option<Alerts>> {
    ALERTS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn tell_problem(text: &str) {
    // SAFETY: the text is valid.
    unsafe { c::nd_alerts_problem(c::Bytes::of(text)) }
}

/// Runs `operation`, whose panic must not unwind into C. After one the alerts can be wrong, so the rules stop.
fn contain<T>(operation: impl FnOnce(&mut Option<Alerts>) -> T) -> Option<T> {
    let mut alerts = lock();
    let result = catch_unwind(AssertUnwindSafe(|| operation(&mut alerts)));
    if result.is_err() {
        *alerts = None;
        tell_problem("a defect stopped the alert rules, until the files are loaded again");
    }
    result.ok()
}

pub(crate) fn load(user: &str, stock: &str, settings: Settings, first_number: u32) {
    contain(|alerts| {
        let alerts = alerts.get_or_insert_with(|| Alerts {
            settings,
            files: Files::default(),
            engine: Engine::new(
                Vec::new(),
                DEFAULT_INTERVAL_MS,
                Saved::starting_at(first_number),
            ),
            refused: BTreeSet::new(),
            shown: HashMap::new(),
            problems: BTreeSet::new(),
        });
        let stock = (!stock.is_empty()).then(|| Path::new(stock));
        let options = EngineOptions::from(settings);
        for problem in alerts.files.load(Path::new(user), stock, options) {
            tell_problem(&problem);
        }
        alerts.refused.clear();
        alerts.start(alerts.taken());
        for problem in alerts.engine.override_problems() {
            tell_problem(&problem);
        }
    });
}

/// # Safety
/// The caller must follow the rules of `netdata_alerts_run`.
pub(crate) unsafe fn run(time_ms: i64, nodes: &[c::Node], stop: *const bool) -> i64 {
    let next = contain(|alerts| {
        let alerts = alerts.as_mut()?;
        // SAFETY: the flag is valid for the call, and changes only atomically. No value below outlives the call: what gets it only
        // borrows it, and MUST NOT keep a clone of the control.
        let stop: &'static AtomicBool = unsafe { AtomicBool::from_ptr(stop.cast_mut()) };
        // SAFETY: the texts are valid for the call.
        let nodes = Nodes::new(
            nodes
                .iter()
                .map(|node| unsafe { read_node(node) })
                .collect(),
        );
        // SAFETY: the caller follows the rules of `netdata_alerts_run`, which are those of `attach`.
        let agent = unsafe { Agent::attach() };
        alerts.run(time_ms, &nodes, agent, stop)
    });
    next.flatten().unwrap_or(i64::MAX)
}

pub(crate) fn after_outage(time_ms: i64) {
    contain(|alerts| {
        if let Some(alerts) = alerts {
            alerts.engine.after_outage(time_ms);
        }
    });
}

pub(crate) fn forget() {
    *lock() = None;
}

/// # Safety
/// The texts must be valid.
unsafe fn read_node(node: &c::Node) -> Node {
    Node {
        // SAFETY: the caller promises it.
        guid: unsafe { node.guid.text() },
        // SAFETY: as above.
        name: unsafe { node.name.text() },
        has_health: node.has_health,
        runs: node.runs,
        online_since_ms: node.is_online.then_some(node.online_since_ms),
    }
}

impl Alerts {
    /// The names of rules that alerts of `health.d` have too.
    fn taken(&self) -> BTreeSet<String> {
        let names: BTreeSet<_> = self.files.alerts().map(|(name, _)| name).collect();
        let is_taken = |name: &&str| {
            // SAFETY: the name is valid.
            unsafe { c::nd_alerts_is_taken(c::Bytes::of(name)) }
        };
        names
            .into_iter()
            .filter(is_taken)
            .map(str::to_owned)
            .collect()
    }

    /// Takes the files into use, without the rules of these names.
    fn start(&mut self, refused: BTreeSet<String>) {
        for (name, path) in self.files.alerts() {
            if refused.contains(name) && !self.refused.contains(name) {
                let path = path.display();
                tell_problem(&format!(
                    "{path}: the alert {name} does not run, because health.d has an alert with this name. Switch that one off, or \
                     take another name"
                ));
            }
        }
        let files = self.files.rules(|name| refused.contains(name));
        self.engine = Engine::new(files, DEFAULT_INTERVAL_MS, self.engine.save());
        self.refused = refused;
    }

    fn run(
        &mut self,
        time_ms: i64,
        nodes: &Nodes,
        agent: Agent,
        stop: &'static AtomicBool,
    ) -> Option<i64> {
        let taken = self.taken();
        if taken != self.refused {
            self.start(taken);
        }
        if self.engine.next_run_ms(time_ms)? > time_ms {
            return self.engine.next_run_ms(time_ms);
        }
        let reads = |guid: &[u8]| nodes.runs(guid);
        let world = World {
            data: netdata_promql::Data::new(agent, &reads, self.settings.pin_window_pages),
            nodes,
            stop,
            options: EngineOptions::from(self.settings),
            answers: RefCell::default(),
        };
        let messages = self.engine.run(time_ms, &world);
        // A query that was stopped looks like one that failed.
        if !stop.load(std::sync::atomic::Ordering::Relaxed) {
            self.find_places(time_ms, &world);
            for message in &messages {
                self.tell(message);
            }
            self.tell_problems();
            let alive: HashSet<u32> = alerts(&self.engine).map(|(_, alert)| alert.id).collect();
            self.shown.retain(|number, _| alive.contains(number));
        }
        self.engine.next_run_ms(time_ms)
    }

    /// Gives each new alert its place.
    fn find_places(&mut self, time_ms: i64, world: &World<'_>) {
        let mut used: HashSet<(&str, String, String)> = HashSet::new();
        for (rule, alert) in alerts(&self.engine) {
            if let Some(Shown { place, .. }) = self.shown.get(&alert.id) {
                used.insert((&rule.name, place.node.clone(), place.chart.clone()));
            }
        }
        for (rule, alert) in alerts(&self.engine) {
            if self.shown.contains_key(&alert.id) {
                continue;
            }
            let selector = rule.query.selector_texts().into_iter().next();
            let rows = selector.map(|text| world.series(&text, time_ms));
            let is_used = |node: &str, chart: &str| {
                used.contains(&(&*rule.name, node.to_owned(), chart.to_owned()))
            };
            let rows = rows.as_deref().map_or(&[][..], Vec::as_slice);
            let place = place::place(rule, &alert.labels, rows, world.nodes, is_used);
            used.insert((&rule.name, place.node.clone(), place.chart.clone()));
            let shown = Shown {
                place,
                changed_ms: None,
                value: None,
            };
            self.shown.insert(alert.id, shown);
        }
    }

    fn tell(&mut self, message: &Message) {
        // The rule ended an alert that never ran here.
        let Some(shown) = self.shown.get_mut(&message.alert) else {
            return;
        };
        let label = |name: &str| text_of(&message.labels, name);
        let annotation = |name: &str| text_of(&message.annotations, name);
        let name = label("alertname");
        let summary = Some(annotation("summary")).filter(|text| !text.is_empty());
        let transition = c::Transition {
            alert: message.alert,
            time_ms: message.time_ms,
            name: c::Bytes::of(name),
            node: c::Bytes::of(&shown.place.node),
            context: c::Bytes::of(&shown.place.context),
            chart: c::Bytes::of(&shown.place.chart),
            chart_name: c::Bytes::of(&shown.place.chart_name),
            from: level(message.from),
            to: level(message.to),
            reason: match message.reason {
                Reason::Value => c::Reason::Value,
                Reason::NoData => c::Reason::NoData,
                Reason::RuleChanged => c::Reason::RuleChanged,
                Reason::Limit => c::Reason::Limit,
                Reason::Removed => c::Reason::Removed,
            },
            value: message.value.unwrap_or(f64::NAN),
            old_value: shown.value.unwrap_or(f64::NAN),
            duration_ms: shown
                .changed_ms
                .map_or(0, |changed| (message.time_ms - changed).max(0)),
            unit: c::Bytes::of(&message.unit),
            summary: c::Bytes::of(summary.unwrap_or(name)),
            info: c::Bytes::of(annotation("description")),
            recipient: c::Bytes::of(message.notify.as_deref().unwrap_or_default()),
            class: c::Bytes::of(label("class")),
            component: c::Bytes::of(label("component")),
            r#type: c::Bytes::of(label("type")),
        };
        // SAFETY: all texts live until the call returns.
        unsafe { c::nd_alerts_changed(&transition) };
        (shown.changed_ms, shown.value) = (Some(message.time_ms), message.value);
    }

    /// Tells each problem of a rule once, as long as it lasts.
    fn tell_problems(&mut self) {
        let problem = |(rule, _, error): (&Rule, _, Option<&str>)| {
            Some(format!("the alert {}: {}", rule.name, error?))
        };
        let problems: BTreeSet<_> = self.engine.alerts().filter_map(problem).collect();
        for problem in problems.difference(&self.problems) {
            tell_problem(problem);
        }
        self.problems = problems;
    }
}

fn alerts(engine: &Engine) -> impl Iterator<Item = (&Rule, &Alert)> {
    engine
        .alerts()
        .flat_map(|(rule, alerts, _)| alerts.values().map(move |alert| (rule, alert)))
}

fn text_of<'a>(labels: &'a Labels, name: &str) -> &'a str {
    let label = labels.iter().find(|label| label.0 == name);
    label.map_or("", |label| &label.1)
}

fn level(level: Level) -> c::Level {
    match level {
        Level::Clear => c::Level::Clear,
        Level::Warning => c::Level::Warning,
        Level::Critical => c::Level::Critical,
    }
}

/// The Agent stores 95 so that it reads 95.00000000000001, which is above 95 and looks bad in a message. It keeps about 7 digits
/// of a value, so 15 lose nothing.
fn without_noise(value: f64) -> f64 {
    format!("{value:.14e}").parse().unwrap_or(value)
}

/// The data of the Agent during one run.
struct World<'a> {
    data: netdata_promql::Data<'a>,
    nodes: &'a Nodes,
    stop: &'static AtomicBool,
    options: EngineOptions,
    /// The answers of queries that ask only for labels, which alerts of one rule share.
    answers: RefCell<HashMap<String, Rc<Vec<Row>>>>,
}

impl World<'_> {
    /// Whom a selector finds. Nobody when that fails: the query of the rule then says why.
    fn series(&self, text: &str, time_ms: i64) -> Rc<Vec<Row>> {
        if let Some(rows) = self.answers.borrow().get(text) {
            return rows.clone();
        }
        let query = Query::new(text, self.options);
        let rows = query.and_then(|query| self.rows(&query, time_ms));
        let rows = Rc::new(rows.unwrap_or_default());
        self.answers.borrow_mut().insert(text.into(), rows.clone());
        rows
    }
}

impl Data for World<'_> {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        let control = Control {
            cancellation: self.stop.into(),
            deadline: Some(Instant::now() + QUERY_TIME),
        };
        // Before the engine has changed anything, so only this rule fails.
        let mut rows = catch_unwind(AssertUnwindSafe(|| {
            query.rows(&self.data, time_ms, &control)
        }))
        .unwrap_or_else(|_| Err("a defect ended the query".into()))?;
        for row in &mut rows {
            row.value = without_noise(row.value);
        }
        Ok(rows)
    }

    fn removed(&self, rule: &Rule, labels: &Labels, time_ms: i64) -> bool {
        let selectors = rule.query.selector_texts().into_iter();
        let rows: Vec<Row> = selectors
            .flat_map(|text| {
                let text = format!("last_over_time({text}[{LOOK_BACK}])");
                self.series(&text, time_ms).to_vec()
            })
            .collect();
        place::is_removed(rule, labels, &rows, self.nodes, time_ms, |node, chart| {
            // SAFETY: the texts are valid.
            let found = unsafe { c::nd_alerts_chart(c::Bytes::of(node), c::Bytes::of(chart)) };
            found.exists.then_some(Chart {
                is_obsolete: found.is_obsolete,
                every_ms: found.every_ms,
                last_ms: found.last_ms,
            })
        })
    }
}
