// SPDX-License-Identifier: GPL-3.0-or-later
//! The one engine of the Agent, and what the Agent gives it.
use crate::{
    definition::Definition,
    files::Files,
    interface as c,
    mail::{Mails, Post, Told},
    nodes::{Node, Nodes},
    place::{self, Chart, LOOK_BACK, Place},
    readers,
    store::{News, State, Store},
    transition::{Origin, Shown, Transition},
};
use netdata_agent::Agent;
use netdata_alert_rules::{
    engine::{Alert, Data, Described, Engine, Message, Reason, Saved},
    file::Rule,
    query::{Labels, Query, Row},
    settings::Level,
};
use netdata_promql::Settings;
use netdata_promql_engine::{EngineOptions, storage::Control};
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    rc::Rc,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// As in Prometheus, for a group without an interval.
const DEFAULT_INTERVAL_MS: i64 = 60_000;
/// The longest time of one query. All rules wait for it.
const QUERY_TIME: Duration = Duration::from_secs(30);
/// How long the end of the Agent waits for messages on their way. Those that need longer are sent again after the start.
const LAST_MESSAGES: Duration = Duration::from_secs(1);
/// The exit code of a script that could not be started, as for the alerts of `health.d`.
const NOT_STARTED: i32 = 128;

static ALERTS: Mutex<Option<Alerts>> = Mutex::new(None);

struct Alerts {
    settings: Settings,
    files: Files,
    engine: Engine,
    store: Store,
    mails: Mails<Script>,
    /// The rules that do not run, because an alert of `health.d` has their name.
    refused: BTreeSet<String>,
    /// Who gets the messages of a rule without `notify`.
    default_recipient: String,
    /// What is known of each alert besides its state, by its number.
    shown: HashMap<u32, Shown>,
    /// The problems of the rules, as they were told.
    problems: BTreeSet<String>,
    /// The rules are other ones than at the last run.
    has_new_rules: bool,
}

fn lock() -> MutexGuard<'static, Option<Alerts>> {
    ALERTS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn tell_problem(text: &str) {
    // SAFETY: the text is valid.
    unsafe { c::nd_alerts_problem(c::Bytes::of(text)) }
}

/// Runs `operation`, whose panic must not unwind into C. After one the alerts can be wrong, so the rules stop. When the files are
/// loaded again, they go on from what is in the database.
fn contain<T>(operation: impl FnOnce(&mut Option<Alerts>) -> T) -> Option<T> {
    let mut alerts = lock();
    let result = catch_unwind(AssertUnwindSafe(|| operation(&mut alerts)));
    if result.is_err() {
        *alerts = None;
        readers::clear();
        tell_problem("a defect stopped the alert rules, until the files are loaded again");
    }
    result.ok()
}

/// # Safety
/// The texts must be valid.
pub(crate) unsafe fn load(options: &c::Options, settings: Settings) {
    // SAFETY: the caller promises it.
    let (user, stock) = unsafe { (options.user.text(), options.stock.text()) };
    // SAFETY: as above.
    let default_recipient = unsafe { options.default_recipient.text() };
    contain(|current| {
        let engine_options = EngineOptions::from(settings);
        let (mut alerts, saved) = match current.take() {
            Some(alerts) => {
                let saved = alerts.engine.save();
                (alerts, saved)
            }
            None => {
                let mut store = Store::default();
                let past = store.load(tell_problem);
                let alerts = Alerts {
                    settings,
                    files: Files::restore(past.files, engine_options),
                    engine: Engine::new(Vec::new(), DEFAULT_INTERVAL_MS, Saved::default()),
                    store,
                    mails: Mails::new(past.mails),
                    refused: BTreeSet::new(),
                    default_recipient: String::new(),
                    shown: past.shown,
                    problems: BTreeSet::new(),
                    has_new_rules: true,
                };
                let new = Saved::starting_at(options.first_number);
                (alerts, past.saved.unwrap_or(new))
            }
        };
        alerts.store.retention_ms = options.retention_ms;
        alerts.default_recipient = default_recipient;
        alerts.store.has_files = false;
        let stock = (!stock.is_empty()).then(|| Path::new(&stock));
        for problem in alerts.files.load(Path::new(&user), stock, engine_options) {
            tell_problem(&problem);
        }
        let taken = alerts.taken();
        alerts.refused.clear();
        alerts.start(taken, saved);
        for problem in alerts.engine.override_problems() {
            tell_problem(&problem);
        }
        readers::publish(&alerts.engine, &alerts.shown);
        *current = Some(alerts);
    });
}

/// # Safety
/// The caller must follow the rules of `netdata_alerts_run`.
pub(crate) unsafe fn run(time_ms: i64, nodes: &[c::Node], stop: *const bool) -> i64 {
    let next = contain(|current| {
        let alerts = current.as_mut()?;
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
        let next = alerts.run(time_ms, &nodes, agent, stop);
        // Queries that were stopped look like queries that failed. The Agent ends, and the next one goes on from the run before.
        if stop.load(Ordering::Relaxed) {
            *current = None;
        }
        next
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

pub(crate) fn stop(time_ms: i64) {
    contain(|current| {
        let Some(mut alerts) = current.take() else {
            return;
        };
        let start = Instant::now();
        while alerts.mails.is_any_on_way() && start.elapsed() < LAST_MESSAGES {
            let mut news = News {
                sent: alerts.mails.collect(),
                ..News::default()
            };
            alerts.save(time_ms, &mut news, false);
            std::thread::sleep(Duration::from_millis(20));
        }
        readers::clear();
        if alerts.store.is_open() || alerts.engine.next_run_ms(time_ms).is_some() {
            alerts.save(time_ms, &mut News::default(), true);
        }
    });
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
            match unsafe { c::nd_alerts_is_taken(c::Bytes::of(name)) } {
                c::Taken::No => false,
                c::Taken::Yes => true,
                c::Taken::Unknown => self.refused.contains(*name),
            }
        };
        names
            .into_iter()
            .filter(is_taken)
            .map(str::to_owned)
            .collect()
    }

    /// Takes the files into use, without the rules of these names.
    fn start(&mut self, refused: BTreeSet<String>, saved: Saved) {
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
        self.engine = Engine::new(files, DEFAULT_INTERVAL_MS, saved);
        self.refused = refused;
        self.has_new_rules = true;
    }

    /// What the rules say now about the alerts that were there before.
    fn find_origins(&mut self) {
        for described in self.engine.described_alerts() {
            if let Some(shown) = self.shown.get_mut(&described.alert.id) {
                shown.origin = origin(
                    &self.files,
                    &mut self.store,
                    &self.engine,
                    &described,
                    &shown.place,
                );
            }
        }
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
            let saved = self.engine.save();
            self.start(taken, saved);
            readers::publish(&self.engine, &self.shown);
        }
        let mut news = News {
            sent: self.mails.collect(),
            ..News::default()
        };
        // Before the rules, which the end of the Agent can stop.
        if !news.sent.is_empty() {
            self.save(time_ms, &mut news, false);
        }
        let next = self.engine.next_run_ms(time_ms);
        let is_due = next.is_some_and(|next| next <= time_ms);
        if is_due {
            news.transitions = self.evaluate(time_ms, nodes, agent, stop)?;
            for transition in changes(&news.transitions) {
                self.mails.add(transition);
            }
        }
        if next.is_none() && !self.mails.is_busy() {
            return None;
        }
        self.save(time_ms, &mut news, false);
        if is_due {
            // After the log, where the readers look for the transitions of these alerts.
            readers::publish(&self.engine, &self.shown);
        }
        changes(&news.transitions).for_each(tell);
        self.tell_problems();
        if self.mails.is_busy() {
            let raised = self.raised();
            let default_recipient = self.default_recipient.clone();
            self.mails.send(&Script {
                raised,
                default_recipient,
            });
        }
        // Messages on their way, and silenced ones, are looked at each second.
        let soon = self.mails.is_busy().then_some(time_ms + 1000);
        soon.into_iter()
            .chain(self.engine.next_run_ms(time_ms))
            .min()
    }

    /// Runs the rules that are due. None when the Agent stops.
    fn evaluate(
        &mut self,
        time_ms: i64,
        nodes: &Nodes,
        agent: Agent,
        stop: &'static AtomicBool,
    ) -> Option<Vec<Transition>> {
        let reads = |guid: &[u8]| nodes.runs(guid);
        let world = World {
            data: netdata_promql::Data::new(agent, &reads, self.settings.pin_window_pages),
            nodes,
            stop,
            options: EngineOptions::from(self.settings),
            answers: RefCell::default(),
        };
        let mut messages = self.engine.run(time_ms, &world);
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        if std::mem::take(&mut self.has_new_rules) {
            self.find_origins();
        }
        self.find_places(time_ms, &world);
        messages.extend(self.beginnings(time_ms, &messages));
        let mut transitions = Vec::new();
        for message in messages {
            // None for an alert that never ran here.
            if let Some(shown) = self.shown.get_mut(&message.alert) {
                let id = self.store.next_transition(message.time_ms);
                transitions.push(shown.change(id, message));
            }
        }
        let alive: HashSet<u32> = alerts(&self.engine).map(|(_, alert)| alert.id).collect();
        self.shown.retain(|number, _| alive.contains(number));
        Some(transitions)
    }

    fn save(&mut self, time_ms: i64, news: &mut News, is_last: bool) {
        let state = State {
            engine: &self.engine,
            shown: &self.shown,
            mails: self.mails.all(),
            files: &self.files,
        };
        if self
            .store
            .save(time_ms, &state, news, is_last, tell_problem)
        {
            self.mails.set_stored();
        }
    }

    /// The first transitions of the alerts with levels that are well.
    fn beginnings(&self, time_ms: i64, messages: &[Message]) -> Vec<Message> {
        let changed: HashSet<u32> = messages.iter().map(|message| message.alert).collect();
        let is_new = |id: u32| {
            let shown = self.shown.get(&id);
            shown.is_some_and(|shown| shown.transition.is_none()) && !changed.contains(&id)
        };
        alerts(&self.engine)
            .filter(|(rule, alert)| rule.settings.has_levels() && is_new(alert.id))
            .map(|(_, alert)| alert.beginning(time_ms))
            .collect()
    }

    /// Gives each new alert its place.
    fn find_places(&mut self, time_ms: i64, world: &World<'_>) {
        let mut used: HashSet<(&str, String, String)> = HashSet::new();
        for (rule, alert) in alerts(&self.engine) {
            if let Some(Shown { place, .. }) = self.shown.get(&alert.id) {
                used.insert((&rule.name, place.node.clone(), place.chart.clone()));
            }
        }
        for described in self.engine.described_alerts() {
            let Described { rule, alert, .. } = described;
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
            let origin = origin(
                &self.files,
                &mut self.store,
                &self.engine,
                &described,
                &place,
            );
            self.shown.insert(alert.id, Shown::new(place, origin));
        }
    }

    /// The raised alerts, the newest first.
    fn raised(&self) -> Vec<Raised> {
        let raised = alerts(&self.engine).filter_map(|(rule, alert)| {
            let shown = self.shown.get(&alert.id)?;
            (alert.told > Level::Clear).then(|| Raised {
                alert: alert.id,
                name: rule.name.clone(),
                node: shown.place.node.clone(),
                level: alert.told,
                since_ms: shown.changed_ms.unwrap_or_default(),
            })
        });
        let mut raised: Vec<_> = raised.collect();
        raised.sort_by_key(|one| (Reverse(one.since_ms), one.alert));
        raised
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

fn origin(
    files: &Files,
    store: &mut Store,
    engine: &Engine,
    described: &Described<'_>,
    place: &Place,
) -> Origin {
    let Described {
        file, rule, alert, ..
    } = described;
    let settings = engine.settings(rule, alert);
    let definition = Definition::new(&place.context, rule, &settings, described.every_ms);
    let path = files.path(file).unwrap_or(Path::new(file));
    Origin {
        name: (*file).into(),
        path: path.display().to_string(),
        line: rule.line,
        expr: rule.query.text.clone(),
        definition: store.define(&definition),
    }
}

/// Without the beginnings, which nobody is told.
fn changes(transitions: &[Transition]) -> impl Iterator<Item = &Transition> {
    transitions.iter().filter(|one| !one.is_beginning())
}

fn tell(transition: &Transition) {
    // SAFETY: all texts live until the call returns.
    unsafe { c::nd_alerts_changed(&for_c(transition)) };
}

/// The texts in it are those of `transition`.
pub(crate) fn for_c(transition: &Transition) -> c::Transition {
    let Transition { place, message, .. } = transition;
    let texts = (&message.labels, &message.annotations);
    c::Transition {
        about: about(place, texts, &message.unit, message.notify.as_deref()),
        uuid: transition.uuid.into_bytes(),
        alert: message.alert,
        number: transition.number,
        time_ms: message.time_ms,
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
        old_value: transition.old_value.unwrap_or(f64::NAN),
        duration_ms: transition.duration_ms,
        raised_for_ms: transition.raised_for_ms,
    }
}

/// `texts`: the labels and the annotations.
pub(crate) fn about(
    place: &Place,
    texts: (&Labels, &Labels),
    unit: &str,
    notify: Option<&str>,
) -> c::About {
    let (labels, annotations) = texts;
    let label = |name: &str| c::Bytes::of(text_of(labels, name));
    let name = text_of(labels, "alertname");
    c::About {
        name: c::Bytes::of(name),
        node: c::Bytes::of(&place.node),
        context: c::Bytes::of(&place.context),
        chart: c::Bytes::of(&place.chart),
        chart_name: c::Bytes::of(&place.chart_name),
        unit: c::Bytes::of(unit),
        summary: c::Bytes::of(summary(annotations, name)),
        info: c::Bytes::of(text_of(annotations, "description")),
        recipient: c::Bytes::of(notify.unwrap_or_default()),
        class: label("class"),
        component: label("component"),
        r#type: label("type"),
    }
}

pub(crate) fn summary<'a>(annotations: &'a Labels, name: &'a str) -> &'a str {
    let summary = Some(text_of(annotations, "summary"));
    summary.filter(|text| !text.is_empty()).unwrap_or(name)
}

struct Raised {
    alert: u32,
    name: String,
    node: String,
    level: Level,
    since_ms: i64,
}

/// Sends messages with `alarm-notify.sh`.
struct Script {
    /// All raised alerts, which each message lists.
    raised: Vec<Raised>,
    default_recipient: String,
}

/// A running script.
struct Letter(*mut c_void);

// SAFETY: C does not care which thread uses it, and one at a time does.
unsafe impl Send for Letter {}

impl Drop for Letter {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: it is not used again.
            unsafe { c::nd_alerts_letter_result(self.0, true) };
        }
    }
}

impl Post for Script {
    type Letter = Letter;

    fn is_silenced(&self, transition: &Transition) -> bool {
        // SAFETY: all texts live until the call returns.
        unsafe { c::nd_alerts_is_silenced(&for_c(transition)) }
    }

    fn send(&self, transition: &Transition, before: &Told, to: &[Option<String>]) -> Letter {
        let (place, origin) = (&transition.place, &transition.origin);
        let others = |level: Level| {
            let others = self.raised.iter().filter(move |one| {
                one.level == level
                    && one.node == place.node
                    && one.alert != transition.message.alert
            });
            let texts = others.map(|one| format!("{}={}", one.name, one.since_ms / 1000));
            texts.collect::<Vec<_>>()
        };
        let (warnings, criticals) = (others(Level::Warning), others(Level::Critical));
        let texts = (warnings.join(","), criticals.join(","));
        let labels = transition.message.labels.iter();
        let labels = labels.filter(|label| label.0 != "alertname");
        let labels: Vec<_> = labels
            .map(|(name, value)| format!("{name} = {value}"))
            .collect();
        let labels = labels.join(", ");
        let to = to.iter().map(|one| one.as_ref());
        let to: Vec<_> = to
            .map(|one| &**one.unwrap_or(&self.default_recipient))
            .collect();
        let to = to.join(" ");
        let mut shown = for_c(transition);
        shown.from = level(before.level);
        shown.old_value = before.value.unwrap_or(f64::NAN);
        shown.about.recipient = c::Bytes::of(&to);
        let letter = c::Letter {
            transition: shown,
            file: c::Bytes::of(&origin.name),
            path: c::Bytes::of(&origin.path),
            line: origin.line,
            expression: c::Bytes::of(&origin.expr),
            labels: c::Bytes::of(&labels),
            warnings: warnings.len(),
            criticals: criticals.len(),
            other_warnings: c::Bytes::of(&texts.0),
            other_criticals: c::Bytes::of(&texts.1),
        };
        // SAFETY: all texts live until the call returns.
        Letter(unsafe { c::nd_alerts_send(&letter) })
    }

    fn result(letter: &mut Letter) -> Option<i32> {
        if letter.0.is_null() {
            return Some(NOT_STARTED);
        }
        // SAFETY: it is not used again after a result.
        let code = unsafe { c::nd_alerts_letter_result(letter.0, false) };
        (code >= 0).then(|| {
            letter.0 = std::ptr::null_mut();
            code
        })
    }
}

fn alerts(engine: &Engine) -> impl Iterator<Item = (&Rule, &Alert)> {
    engine
        .alerts()
        .flat_map(|(rule, alerts, _)| alerts.values().map(move |alert| (rule, alert)))
}

pub(crate) fn text_of<'a>(labels: &'a Labels, name: &str) -> &'a str {
    let label = labels.iter().find(|label| label.0 == name);
    label.map_or("", |label| &label.1)
}

pub(crate) fn level(level: Level) -> c::Level {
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
