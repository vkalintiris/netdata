// SPDX-License-Identifier: GPL-3.0-or-later
//! Plays the scenarios of `tests/health-engine` on this crate over hosts of the model, and compares with their traces, which the
//! engine in C wrote. The README there says what the steps and the records are. What only the engine does (`var`, `eval`,
//! `expression`) is left to the tests of the engine.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use nd_base::{Algorithm, DbMode};
use nd_config::Config;
use nd_memdb::{MemTier, MemoryMode};
use nd_model::collect::{Now, Timing};
use nd_model::{
    Backfill, Chart, ChartSpec, Dimension, DimensionSpec, Hooks, Host, HostData, HostSpec,
    HostTier, Hosts, LabelSource, Labels,
};
use nd_sqlite::{Database, Location};
use netdata_health_engine::definition::uuid;
use netdata_health_engine::engine::{ChartId, Node as _, Reading, Status};
use netdata_health_engine::log::{Event, State, flags};
use serde_json::{Map, Value, json};

use crate::busy::Db;
use crate::health::lock;
use crate::host::Pinned;
use crate::life::Changes;
use crate::messages::MOST_AT_ONCE;
use crate::node::{Agent, in_words};
use crate::sql::each;
use crate::{Clock, Health, Parts, Paths, Rounds, Script, Scripts, Settings};

const SECOND_US: u64 = 1_000_000;
const FIRST_ID: u32 = 1_000_000_000;
const NUMBERS_PER_NODE: u32 = 1_000_000;

type Loading = Box<dyn Fn(&Health) + Send + Sync>;

/// What the tests see of the inside.
#[derive(Default)]
pub(crate) struct Probe {
    /// The numbers of the alerts and entries begin here. 0: where they do in the daemon.
    first: AtomicU32,
    began: Mutex<Vec<Value>>,
    entries: Mutex<Vec<(Event, State)>>,
    /// Called for each row of a log that is read.
    pub(crate) loading: OnceLock<Loading>,
    /// Called when the log of a host is read, and its first alerts are about to be made.
    pub(crate) beginning: OnceLock<Loading>,
    /// Called for each chart that rules fit, before its alerts are made.
    pub(crate) attaching: OnceLock<Loading>,
}

impl Probe {
    pub(crate) fn attach(&self, health: &Health) {
        if let Some(attaching) = self.attaching.get() {
            attaching(health);
        }
    }

    pub(crate) fn begin(&self, node: Pinned<'_>) {
        if let Some(beginning) = self.beginning.get() {
            beginning(node.health);
        }
        let first = self.first.load(Ordering::Relaxed);
        if first == 0 {
            return;
        }
        // In C the labels are always noted at the start, and make all alerts a second time. The scenarios have that.
        node.of.life.note(Changes::LABELS);
        node.of.log.set_numbers(first, NUMBERS_PER_NODE);
        for entry in node.of.log.entries().iter().rev() {
            let (event, state) = (&entry.event, entry.now());
            lock(&self.began).push(json!({
                "r": "loaded",
                "e": event.number - FIRST_ID,
                "a": event.alert - FIRST_ID,
                "event": event.event,
                "name": text(&event.name),
                "chart": text(&event.chart),
                "when": event.when,
                "from": event.old_status.name(),
                "to": event.status.name(),
                "delay_until": event.due,
                "sent": state.sent_at,
                "last_repeat": event.last_repeat,
                "flags": state.flags,
            }));
        }
    }

    pub(crate) fn load(&self, health: &Health) {
        if let Some(loading) = self.loading.get() {
            loading(health);
        }
    }

    pub(crate) fn tell(&self, event: &Event, state: &State) {
        lock(&self.entries).push((event.clone(), state.clone()));
    }
}

/// Each look at it takes a microsecond.
#[derive(Default)]
pub(crate) struct TestClock {
    pub(crate) realtime: AtomicU64,
    pub(crate) monotonic: AtomicU64,
}

impl TestClock {
    pub(crate) fn at(seconds: u64) -> Arc<Self> {
        let clock = Self::default();
        clock.set(seconds * SECOND_US, 86_400 * SECOND_US);
        Arc::new(clock)
    }

    pub(crate) fn set(&self, realtime: u64, monotonic: u64) {
        self.realtime.store(realtime, Ordering::Relaxed);
        self.monotonic.store(monotonic, Ordering::Relaxed);
    }

    /// Both go on.
    pub(crate) fn pass(&self, seconds: u64) {
        self.realtime
            .fetch_add(seconds * SECOND_US, Ordering::Relaxed);
        self.monotonic
            .fetch_add(seconds * SECOND_US, Ordering::Relaxed);
    }
}

impl Clock for TestClock {
    fn realtime_us(&self) -> u64 {
        self.realtime.fetch_add(1, Ordering::Relaxed)
    }

    fn monotonic_us(&self) -> u64 {
        self.monotonic.fetch_add(1, Ordering::Relaxed)
    }
}

/// Writes down the lines. The scripts end at once.
#[derive(Default)]
pub(crate) struct Written {
    pub(crate) lines: Mutex<Vec<Vec<u8>>>,
    pub(crate) hangs: std::sync::atomic::AtomicBool,
    /// None can be started.
    pub(crate) fails: std::sync::atomic::AtomicBool,
    /// Those with this in their line cannot be started.
    pub(crate) bad: Mutex<Option<&'static str>>,
    /// What they end with.
    pub(crate) code: std::sync::atomic::AtomicI32,
    /// Those whose end the daemon has not seen, by their number, and whether they hang.
    pub(crate) running: Arc<Mutex<BTreeMap<usize, bool>>>,
    started: std::sync::atomic::AtomicUsize,
}

struct Ended {
    code: Option<i32>,
    number: usize,
    running: Arc<Mutex<BTreeMap<usize, bool>>>,
}

impl Drop for Ended {
    fn drop(&mut self) {
        lock(&self.running).remove(&self.number);
    }
}

impl Script for Ended {
    fn id(&self) -> Option<u32> {
        None
    }

    fn result(&mut self) -> Option<i32> {
        self.code
    }
}

impl Scripts for Written {
    fn start(&self, line: &[u8]) -> Option<Box<dyn Script>> {
        if self.fails.load(Ordering::Relaxed) {
            return None;
        }
        let bad = lock(&self.bad).map(str::as_bytes);
        if bad.is_some_and(|bad| line.windows(bad.len()).any(|part| part == bad)) {
            return None;
        }
        lock(&self.lines).push(line.to_vec());
        let number = self.started.fetch_add(1, Ordering::Relaxed);
        let hangs = self.hangs.load(Ordering::Relaxed);
        lock(&self.running).insert(number, hangs);
        Some(Box::new(Ended {
            code: (!hangs).then(|| self.code.load(Ordering::Relaxed)),
            number,
            running: self.running.clone(),
        }))
    }
}

impl Written {
    /// The arguments of the scripts since the last call, the program first.
    pub(crate) fn take(&self) -> Vec<Vec<String>> {
        let lines = std::mem::take(&mut *lock(&self.lines));
        lines.iter().map(|line| arguments(line)).collect()
    }
}

/// As the shell reads a line of ours.
fn arguments(line: &[u8]) -> Vec<String> {
    let line = line.strip_suffix(b" >/dev/null").expect("no output");
    let line = line.strip_prefix(b"exec ").expect("no shell that waits");
    let (mut arguments, mut argument) = (Vec::new(), Vec::new());
    let (mut is_quoted, mut bytes) = (false, line.iter());
    while let Some(&byte) = bytes.next() {
        match byte {
            b'\'' => is_quoted = !is_quoted,
            b'\\' if !is_quoted => argument.extend(bytes.next()),
            b' ' if !is_quoted => arguments.push(text(&std::mem::take(&mut argument))),
            _ => argument.push(byte),
        }
    }
    arguments.push(text(&argument));
    arguments
}

/// What the daemon connects.
#[derive(Default)]
pub(crate) struct Daemon(OnceLock<Arc<Health>>);

impl Daemon {
    fn health(&self) -> Option<&Arc<Health>> {
        self.0.get()
    }
}

impl Hooks for Daemon {
    fn host_changed(&self, host: &Arc<Host>) {
        if let Some(health) = self.health() {
            health.host_changed(host);
        }
    }
    fn host_archiving(&self, host: &Arc<Host>) {
        if let Some(health) = self.health() {
            health.host_archiving(host);
        }
    }
    fn host_revived(&self, host: &Arc<Host>) {
        if let Some(health) = self.health() {
            health.host_revived(host);
        }
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        if let Some(health) = self.health() {
            health.chart_changed(chart);
        }
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        if let Some(health) = self.health() {
            health.chart_removed(chart);
        }
    }
    /// As the contexts of the daemon would say it.
    fn host_data(&self, host: &Host) -> HostData {
        let retention = host
            .charts()
            .iter()
            .find_map(|chart| chart.retention(None, 1 << 40));
        let count = u64::from(retention.is_some());
        HostData {
            retention,
            metrics: count,
            instances: count,
            contexts: count,
            collected_metrics: count,
            ..HostData::default()
        }
    }
}

/// A daemon that has only alerts.
pub(crate) struct Stage {
    pub(crate) health: Arc<Health>,
    pub(crate) hosts: Arc<Hosts>,
    pub(crate) local: Arc<Host>,
    pub(crate) clock: Arc<TestClock>,
    pub(crate) scripts: Arc<Written>,
    pub(crate) database: Arc<Database>,
}

pub(crate) struct Setup<'a> {
    pub(crate) directory: &'a Path,
    pub(crate) clock: Arc<TestClock>,
    pub(crate) history: u32,
    /// Seconds until a host that went away is archived.
    pub(crate) cleanup_hosts_after: i64,
    pub(crate) scripts_at_once: usize,
    pub(crate) database: Arc<Database>,
    pub(crate) page: Arc<dyn crate::Page>,
    pub(crate) cloud: Arc<dyn crate::Cloud>,
}

pub(crate) fn database(location: Location) -> Arc<Database> {
    nd_sqlite::init_library().expect("SQLite starts");
    let config = nd_sqlite::Config::new(location, nd_sqlite::Settings::default());
    Arc::new(nd_sqlite::open_meta(&config).expect("a database"))
}

impl<'a> Setup<'a> {
    pub(crate) fn new(directory: &'a Path) -> Self {
        Self {
            directory,
            clock: TestClock::at(1_700_000_000),
            history: 3600,
            cleanup_hosts_after: 1 << 30,
            scripts_at_once: MOST_AT_ONCE,
            database: database(Location::Memory),
            page: Arc::new(()),
            cloud: Arc::new(()),
        }
    }
}

pub(crate) fn host_spec<'a>(guid: &'a str, name: &'a str, history: u32) -> HostSpec<'a> {
    HostSpec {
        machine_guid: guid,
        hostname: name,
        registry_hostname: name,
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v1",
        update_every: 1,
        ephemeral: false,
        system: Arc::default(),
        mode: DbMode::Ram,
        history,
        tiers: [HostTier {
            engine: Arc::new(MemTier::new(MemoryMode::Ram, history, 1)),
            grouping: 1,
        }]
        .into(),
    }
}

impl Stage {
    /// The files of the alerts are in `health.d` of the directory.
    pub(crate) fn new(setup: Setup<'_>) -> Self {
        let Setup {
            directory,
            clock,
            history,
            cleanup_hosts_after,
            scripts_at_once,
            database,
            page,
            cloud,
        } = setup;
        let config = Config::new();
        config.load(&directory.join("netdata.conf"), true);
        config.set("health", "enable stock health configuration", "no");
        if !config.exists("health", "script to execute on alarm") {
            config.set("health", "script to execute on alarm", "/bin/true");
        }
        let mut settings = Settings::load(
            &config,
            &Paths {
                user_config: directory,
                stock_config: &directory.join("stock"),
                plugins: directory,
                lib: directory,
            },
        );
        settings.scripts_at_once = scripts_at_once;
        let scripts = Arc::new(Written::default());
        let health = Health::new(Parts {
            settings,
            clock: clock.clone(),
            database: database.clone(),
            scripts: scripts.clone(),
            page,
            cloud,
        });
        let hooks = Arc::new(Daemon::default());
        assert!(hooks.0.set(health.clone()).is_ok());
        let hosts = Hosts::new(
            nd_model::Settings {
                gap_when_lost: 3,
                backfill: Backfill::None,
                cleanup_obsolete_charts_after: 1 << 30,
                cleanup_orphan_hosts_after: cleanup_hosts_after,
                cleanup_ephemeral_hosts_after: 1 << 30,
            },
            hooks,
        );
        health.set_hosts(&hosts);
        let spec = host_spec("00000000-0000-4000-8000-000000000000", "unittest", history);
        let local = hosts
            .define_localhost(&spec, health.clock())
            .expect("a host");
        health.load();
        Self {
            health,
            hosts,
            local,
            clock,
            scripts,
            database,
        }
    }

    pub(crate) fn chart(&self, host: &Arc<Host>, step: &Value) -> Arc<Chart> {
        let of = |key: &str, other: &'static str| -> String {
            step.get(key)
                .and_then(Value::as_str)
                .unwrap_or(other)
                .into()
        };
        let id = of("id", "");
        let (type_id, short) = id.split_once('.').expect("an id with a dot");
        let chart = host
            .define_chart(
                &ChartSpec {
                    type_id,
                    id: short,
                    name: &of("name", ""),
                    title: "title",
                    units: &of("units", "units"),
                    family: &of("family", "family"),
                    context: &of("context", ""),
                    plugin: "health-trace",
                    module: &of("module", ""),
                    priority: 1,
                    update_every: step.get("every").map_or(1, integer) as u32,
                    ..ChartSpec::default()
                },
                self.health.clock(),
            )
            .expect("a chart");
        let labels = labels(step);
        chart.change_labels(|known| {
            let mut new = labels.clone();
            for name in ["_collect_plugin", "_collect_module"] {
                if let Some(value) = known.get(name) {
                    new.add(name, value.as_str(), LabelSource::AUTO);
                }
            }
            known.replace_all(&new);
        });
        for dimension in step
            .get("dims")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let text = |key: &str| dimension.get(key).and_then(Value::as_str).unwrap_or("");
            let number = |key: &str| dimension.get(key).map_or(1, integer) as i32;
            let algorithm = match text("algo") {
                "" => Algorithm::Absolute,
                name => Algorithm::from_name(name),
            };
            let spec = DimensionSpec {
                id: text("id"),
                name: text("name"),
                algorithm,
                multiplier: number("mul"),
                divisor: number("div"),
                ..DimensionSpec::default()
            };
            chart
                .define_dimension(&spec, self.health.clock())
                .expect("a dimension");
        }
        chart
    }

    pub(crate) fn collect(&self, chart: &Arc<Chart>, values: &[(&str, i64)]) {
        self.collect_at(chart, self.health.clock(), values);
    }

    /// With the time of the samples, which can be from another computer.
    pub(crate) fn collect_at(&self, chart: &Arc<Chart>, at: i64, values: &[(&str, i64)]) {
        self.collect_at_us(chart, at as u64 * SECOND_US, values);
    }

    pub(crate) fn collect_at_us(&self, chart: &Arc<Chart>, at: u64, values: &[(&str, i64)]) {
        let wall = self.health.clock() as u64 * SECOND_US;
        let now = Now {
            wall,
            since_boot: (self.clock.monotonic_us() / SECOND_US) as i64,
        };
        let mut update = chart.begin_update(now).expect("a chart that is there");
        for (id, value) in values {
            let dimension = chart.find_dimension(id).expect("a known dimension");
            update.set(&dimension, *value).expect("a known dimension");
        }
        update.finish(Timing::At(at));
    }
}

pub(crate) fn labels(step: &Value) -> Labels {
    let mut labels = Labels::default();
    for (name, value) in step
        .get("labels")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let value = value.as_str().map_or_else(|| value.to_string(), Into::into);
        labels.add(name, &*value, LabelSource::AUTO);
    }
    labels
}

fn integer(value: &Value) -> i64 {
    match value {
        Value::Bool(value) => (*value).into(),
        Value::Number(number) => number
            .as_i64()
            .unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64),
        Value::String(text) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// A byte B that is no UTF-8 is the character U+F700 + B.
fn text(bytes: &[u8]) -> String {
    let mut text = String::new();
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        let of_byte = |byte: &u8| char::from_u32(0xf700 + u32::from(*byte)).expect("a character");
        text.extend(chunk.invalid().iter().map(of_byte));
    }
    text
}

fn real(value: f64) -> Value {
    if value.is_nan() {
        json!("nan")
    } else if value.is_infinite() {
        json!(if value > 0.0 { "inf" } else { "-inf" })
    } else {
        json!(value)
    }
}

/// Numbers are equal if they are the same number, whether or not it was written with a point.
fn is_same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| is_same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| is_same(a, b)))
        }
        _ => a == b,
    }
}

/// These are compared, each kind in its order.
const COMPARED: [&str; 13] = [
    "loaded", "context", "data", "sleep", "entry", "message", "state", "gone", "alerts", "counts",
    "saved", "freed", "switched",
];

/// The record of a clock that was set back so far that charts do not wait for it, as they do in C.
const SET_BACK: &str = "set back";

type Defined = (Arc<Chart>, Vec<Arc<Dimension>>);

struct Player {
    stage: Stage,
    directory: PathBuf,
    steps: std::vec::IntoIter<Value>,
    now: u64,
    monotonic: u64,
    set_back: u64,
    run: Option<(Value, i64, i64)>,
    /// By their numbers in the trace, with their dimensions in the order of the scenario.
    charts: Vec<Option<Defined>>,
    trace: Vec<Value>,
    data: HashMap<usize, Value>,
    contexts: HashMap<String, Value>,
    states: BTreeMap<u32, Map<String, Value>>,
    names: HashMap<usize, String>,
    counts: Option<Value>,
    /// By so many seconds the clock was set since the last round.
    set: i64,
    /// What the last message of each alert said.
    told: HashMap<u64, String>,
}

/// What is left of one run for the next one.
struct Before {
    database: Arc<Database>,
    told: HashMap<u64, String>,
}

impl Player {
    fn new(directory: &Path, steps: Vec<Value>, database: Arc<Database>) -> Self {
        let mut steps = steps.into_iter();
        let start = steps.next().expect("a first step");
        let at = start.get("at").map_or(1_700_000_000, integer) as u64;
        let setup = Setup {
            clock: TestClock::at(at),
            history: start.get("history").map_or(3600, integer) as u32,
            database,
            ..Setup::new(directory)
        };
        let stage = Stage::new(setup);
        stage.health.probe.first.store(FIRST_ID, Ordering::Relaxed);
        stage.local.change_labels(|known| {
            known.replace_all(&labels(&start));
        });
        Self {
            stage,
            directory: directory.into(),
            steps,
            now: at * SECOND_US,
            monotonic: 86_400 * SECOND_US,
            set_back: 0,
            run: None,
            charts: Vec::new(),
            trace: Vec::new(),
            data: HashMap::new(),
            contexts: HashMap::new(),
            states: BTreeMap::new(),
            names: HashMap::new(),
            counts: None,
            set: 0,
            told: HashMap::new(),
        }
    }

    fn play(mut self) -> (Vec<Value>, Before) {
        let health = self.stage.health.clone();
        let mut rounds = Rounds::default();
        loop {
            // In C, and so in the traces, alerts are off then until the clock is there again. `tests` has what we do.
            if std::mem::take(&mut self.set) < 0 {
                rounds.watch = Default::default();
            }
            let next = health.round(&mut rounds);
            health.finish_messages();
            if !self.play_until(next) {
                break;
            }
        }
        health.stop();
        health.stop_messages();
        health.save_waiting();
        self.write_told();
        self.write_saved();
        let before = Before {
            database: self.stage.database.clone(),
            told: self.told,
        };
        (self.trace, before)
    }

    fn agent<T>(&self, work: impl FnOnce(&mut Agent<'_>) -> T) -> T {
        let stage = &self.stage;
        stage
            .health
            .with_node(&stage.local, |node| work(&mut Agent::new(node)))
    }

    fn play_until(&mut self, time: i64) -> bool {
        self.write_told();
        self.write_states();
        self.trace.push(json!({"r": "sleep", "until": time}));
        while ((self.now / SECOND_US) as i64) < time {
            if let Some(run) = self.run.take() {
                self.play_second(run);
                continue;
            }
            let Some(step) = self.steps.next() else {
                self.write_data();
                return false;
            };
            self.step(&step);
            self.stage.health.save_waiting();
        }
        self.write_data();
        true
    }

    fn set_clocks(&mut self, now: u64, monotonic: u64) {
        (self.now, self.monotonic) = (now, monotonic);
        let clock = &self.stage.clock;
        clock.set(now + self.set_back * 10_000, monotonic);
    }

    fn play_second(&mut self, (step, second, left): (Value, i64, i64)) {
        self.set_clocks(self.now + SECOND_US, self.monotonic + SECOND_US);
        let now = (self.now / SECOND_US) as i64;
        let charts = step.get("set").and_then(Value::as_object);
        for (id, values) in charts.into_iter().flatten() {
            let (_, chart) = self.find(id);
            let every = i64::from(chart.update_every());
            if now % every != 0 {
                continue;
            }
            let sample = (second / every) as usize;
            let values = values.as_object().expect("values");
            let values: Vec<(&str, i64)> = values
                .iter()
                .filter_map(|(id, value)| {
                    let value = match value {
                        Value::Array(samples) => &samples[sample % samples.len()],
                        value => value,
                    };
                    (!value.is_null()).then(|| (id.as_str(), integer(value)))
                })
                .collect();
            if !values.is_empty() {
                self.stage.collect(&chart, &values);
            }
        }
        if left > 1 {
            self.run = Some((step, second + 1, left - 1));
        }
    }

    fn find(&self, id: &str) -> (usize, Arc<Chart>) {
        let mut charts = self.charts.iter().enumerate();
        let found = charts.find_map(|(number, chart)| {
            let (chart, _) = chart.as_ref()?;
            (*chart.id == *id).then(|| (number, chart.clone()))
        });
        found.unwrap_or_else(|| panic!("no chart {id}"))
    }

    fn step(&mut self, step: &Value) {
        let text_of = |key: &str| step.get(key).and_then(Value::as_str).unwrap_or("");
        let health = self.stage.health.clone();
        let local = self.stage.local.clone();
        match text_of("do") {
            "run" => self.run = Some((step.clone(), 0, step.get("n").map_or(1, integer))),
            "chart" => {
                let chart = self.stage.chart(&local, step);
                let is_known = |known: &Option<(Arc<Chart>, _)>| {
                    known
                        .as_ref()
                        .is_some_and(|(known, _)| Arc::ptr_eq(known, &chart))
                };
                if !self.charts.iter().any(is_known) {
                    let dimensions = chart.dimensions();
                    self.charts.push(Some((chart, dimensions)));
                }
            }
            "obsolete" => self.find(text_of("chart")).1.set_obsolete(health.clock()),
            "free" => {
                let (number, chart) = self.find(text_of("chart"));
                chart.set_obsolete(health.clock());
                chart.remove();
                self.charts[number] = None;
                self.names.remove(&number);
                self.trace
                    .push(json!({"r": "freed", "c": number, "now": health.clock()}));
            }
            "variable" => {
                let value = step["value"].as_f64().expect("a number");
                match step.get("chart") {
                    Some(_) => self
                        .find(text_of("chart"))
                        .1
                        .variables
                        .set(text_of("name"), value),
                    None => local.variables.set(text_of("name"), value),
                };
            }
            "labels" => {
                let is_changed = local.change_labels(|known| {
                    known.replace_all(&labels(step));
                });
                if is_changed {
                    health.of_host(&local).life.note(Changes::LABELS);
                }
            }
            "label" => {
                let (_, chart) = self.find(text_of("chart"));
                let flags = chart.flags();
                chart.change_labels(|known| {
                    known.add(text_of("name"), text_of("value"), LabelSource::AUTO);
                });
                // this collector does not ask for a new look at the alerts
                let asked = nd_model::ChartFlags::PENDING_LABEL_RECHECK
                    | nd_model::ChartFlags::PENDING_HEALTH_INITIALIZATION;
                chart.clear_flags(asked & !flags);
            }
            "disconnect" => {
                health.child_disconnected(&local, true);
                health.switch(&local, true);
            }
            "switch" => {
                let name = text_of("alert");
                let is_on = step["on"] == json!(1) || step["on"] == json!(true);
                let request = crate::page::Request {
                    command: if is_on {
                        crate::page::Command::Enable
                    } else {
                        crate::page::Command::Disable
                    },
                    id: &crate::page::id_of(name.as_bytes()),
                    added: b"",
                    payload: b"",
                    is_saved: false,
                };
                let is_done = health.configure(&request).status < 300;
                let mut record = json!({"r": "switched", "alert": name, "now": health.clock()});
                if is_done {
                    record["on"] = json!(i32::from(is_on));
                }
                self.trace.push(record);
            }
            "silence" => {
                health.manage(text_of("query").as_bytes());
            }
            "file" => {
                let path = self.directory.join("health.d").join(text_of("name"));
                std::fs::write(path, text_of("text")).expect("the file is written");
            }
            "reload" => health.reload(),
            "suspend" => {
                let seconds = step.get("seconds").map_or(0, integer);
                self.set_back += u64::from(seconds < 0);
                self.set += seconds;
                if seconds <= -60 {
                    // charts start again at it
                    self.trace.push(json!({"r": SET_BACK}));
                }
                let now = self.now.wrapping_add_signed(seconds * SECOND_US as i64);
                let monotonic = self.stage.clock.monotonic_us();
                self.set_clocks(now, monotonic);
            }
            // the engine alone
            "expression" => {}
            other => panic!("unknown step {other}"),
        }
    }

    /// What was told since the last call: the entries and the messages.
    fn write_told(&mut self) {
        let probe = &self.stage.health.probe;
        self.trace.append(&mut lock(&probe.began));
        let mut numbers = HashMap::new();
        for (event, state) in std::mem::take(&mut *lock(&probe.entries)) {
            let units = state.texts.as_ref().map(|texts| texts.units.to_vec());
            let units = units.unwrap_or_default();
            let mut record = json!({
                "r": "entry",
                "e": event.number - FIRST_ID,
                "a": event.alert - FIRST_ID,
                "event": event.event,
                "when": event.when,
                "from": event.old_status.name(),
                "to": event.status.name(),
                "old": real(event.old_value),
                "new": real(event.value),
                "old_text": text(&in_words(event.old_value, &units)),
                "new_text": text(&in_words(event.value, &units)),
                "delay": event.delay,
                "delay_until": event.due,
                "duration": event.duration,
                "raised_for": event.raised_for,
                "flags": state.flags,
            });
            if event.old_status == Status::Removed {
                record["name"] = json!(text(&event.name));
                record["chart"] = json!(text(&event.chart));
                record["hash"] = json!(uuid(event.hash));
            }
            if event.replaces != 0 {
                record["replaces"] = json!(event.replaces - FIRST_ID);
            }
            numbers.insert(event.number.to_string(), event.number - FIRST_ID);
            self.trace.push(record);
        }
        for of in self.stage.scripts.take() {
            let number: i64 = of[3].parse().expect("a number");
            let alert: u64 = of[4].parse().expect("a number");
            self.told.insert(alert - u64::from(FIRST_ID), of[9].clone());
            self.trace.push(json!({
                "r": "message",
                "e": number - i64::from(FIRST_ID),
                "exec": of[0],
                "to": of[1],
                "summary": of[30],
                "info": of[17],
                "expression": of[20],
                "error": of[21],
                "raised_for": of[15].parse::<i64>().expect("a number"),
                "warning_count": of[22].parse::<i64>().expect("a number"),
                "critical_count": of[23].parse::<i64>().expect("a number"),
                "warnings": of[24],
                "criticals": of[25],
            }));
        }
    }

    fn write_states(&mut self) {
        let stage = &self.stage;
        let (alerts, counts) = stage.health.with_node(&stage.local, |node| {
            let entries = node.of.log.entries();
            let alerts = node.with_engine(|engine| {
                let alerts = engine.alerts().map(|alert| {
                    let now = alert.shown.now();
                    let shown = now.state;
                    let entry = entries.iter().find(|entry| {
                        entry.event.global_id == now.last.global_id
                            && entry.event.transition == now.last.transition
                    });
                    let record = json!({
                        "status": shown.status.name(),
                        "old_status": alert.old_status.name(),
                        "value": real(shown.value),
                        "old_value": real(alert.old_value),
                        "change_value": real(shown.changed_value),
                        "change": shown.changed,
                        "updated": shown.updated,
                        "next": shown.next,
                        "after": shown.after,
                        "before": shown.before,
                        "delay_until": shown.delay_until,
                        "delay_up": alert.delay_up,
                        "delay_down": alert.delay_down,
                        "delay_last": shown.last_delay,
                        "last_repeat": shown.last_repeat,
                        "repeats": shown.repeats,
                        "flags": shown.flags,
                        "transition": entry.map_or(-1, |entry| i64::from(entry.event.number - FIRST_ID)),
                        "summary": text(alert.shown.summary(&now)),
                        "info": text(alert.shown.info(&now)),
                    });
                    let Value::Object(record) = record else {
                        unreachable!("it is an object");
                    };
                    (alert.shown.number - FIRST_ID, record)
                });
                alerts.collect::<BTreeMap<_, _>>()
            });
            // the trace has them in the order in which they were made
            let mut alerts = alerts;
            let made = node.of.alerts.list().into_iter();
            let made = made.filter_map(|alert| {
                let number = alert.number - FIRST_ID;
                Some((number, alerts.remove(&number)?))
            });
            let alerts: Vec<_> = made.collect();
            (alerts, node.of.life.counts().unwrap_or_default())
        });
        let mut now = BTreeMap::new();
        for (number, mut state) in alerts {
            let old = self.states.get(&number);
            // the log forgets entries, and the trace remembers which one was the last
            if let Some(old) = old
                && state["transition"] == json!(-1)
            {
                state["transition"] = old["transition"].clone();
            }
            let mut record = Map::new();
            for (key, value) in &state {
                if old.is_none_or(|old| !is_same(&old[key], value)) {
                    record.insert(key.clone(), value.clone());
                }
            }
            if !record.is_empty() {
                record.insert("r".into(), json!("state"));
                record.insert("a".into(), json!(number));
                self.trace.push(Value::Object(record));
            }
            now.insert(number, state);
        }
        for number in self
            .states
            .keys()
            .filter(|number| !now.contains_key(number))
        {
            self.trace.push(json!({"r": "gone", "a": number}));
        }
        self.states = now;

        let counts = json!({
            "r": "counts",
            "clear": counts.clear,
            "warning": counts.warning,
            "critical": counts.critical,
            "undefined": counts.undefined,
            "uninitialized": counts.uninitialized,
        });
        let none = json!({
            "r": "counts", "clear": 0, "warning": 0, "critical": 0, "undefined": 0, "uninitialized": 0,
        });
        if *self.counts.get_or_insert(none) != counts {
            self.trace.push(counts.clone());
            self.counts = Some(counts);
        }

        for (number, chart) in self.charts.iter().enumerate() {
            let Some((chart, _)) = chart else {
                continue;
            };
            let shown = stage.health.of_chart(chart);
            let mut names = String::from("linked:");
            for alert in shown.alerts() {
                names.push(' ');
                names.push_str(&text(&alert.config.rule.definition.rule.name));
            }
            if !self.names.contains_key(&number) && names == "linked:" {
                continue;
            }
            if self.names.get(&number) != Some(&names) {
                self.trace
                    .push(json!({"r": "alerts", "c": number, "names": names}));
                self.names.insert(number, names);
            }
        }
    }

    fn write_data(&mut self) {
        let mut records = Vec::new();
        let mut contexts = HashMap::new();
        for (number, chart) in self.charts.iter().enumerate() {
            let Some((chart, dimensions)) = chart else {
                continue;
            };
            let id = ChartId(self.stage.health.of_chart(chart).number);
            let context = chart.info().context.to_string();
            if !contexts.contains_key(&context) {
                let of = self.stage.health.of_host(&self.stage.local);
                let charts = of.charts_in(&context);
                let place = |of_context: &Arc<Chart>| {
                    let is_this = |chart: &Option<(Arc<Chart>, _)>| {
                        chart
                            .as_ref()
                            .is_some_and(|(chart, _)| Arc::ptr_eq(chart, of_context))
                    };
                    self.charts.iter().position(is_this)
                };
                let charts: Vec<_> = charts.iter().filter_map(place).collect();
                let record = json!({"r": "context", "name": context, "charts": charts});
                contexts.insert(context.clone(), record.clone());
                if self.contexts.get(&context) != Some(&record) {
                    records.push(record);
                }
            }

            let record = self.agent(|agent| {
                let state = agent.collection(id);
                let (first, last) = agent.stored(id);
                let of = |dimension: &Arc<Dimension>| {
                    let read = |agent: &Agent<'_>, reading| {
                        let value = agent.dimension(id, dimension.id.as_bytes(), reading);
                        real(value.expect("a dimension"))
                    };
                    json!([
                        read(agent, Reading::Stored),
                        read(agent, Reading::Collected),
                        read(agent, Reading::CollectedAt),
                    ])
                };
                let mut record = json!({
                    "r": "data",
                    "c": number,
                    "collected": state.last,
                    "collections": state.samples,
                    "first": first,
                    "last": last,
                    "dims": dimensions.iter().map(of).collect::<Vec<_>>(),
                });
                if state.obsolete {
                    record["obsolete"] = json!(1);
                }
                record
            });
            if self.data.get(&number) != Some(&record) {
                records.push(record.clone());
                self.data.insert(number, record);
            }
        }
        self.contexts.extend(contexts);
        self.trace.append(&mut records);
    }

    fn write_saved(&mut self) {
        const SAVED: &str = "SELECT unique_id, alarm_id, new_status, when_key, updated_by_id, flags, exec_run_timestamp, \
            exec_code, delay_up_to_timestamp, last_repeat FROM health_log_detail ORDER BY unique_id, rowid";
        let conn = self.stage.database.lock().expect("a database");
        let trace = &mut self.trace;
        let read = each(Db::patient(&conn), SAVED, &[], |row| {
            let status = [
                Status::Removed,
                Status::Undefined,
                Status::Uninitialized,
                Status::Clear,
                Status::Warning,
                Status::Critical,
            ];
            let status = status
                .iter()
                .find(|status| **status as i64 == row.number(2));
            let mut record = json!({
                "r": "saved",
                "e": row.number(0) - i64::from(FIRST_ID),
                "a": row.number(1) - i64::from(FIRST_ID),
                "status": status.expect("a status").name(),
                "when": row.number(3),
                "flags": row.number(5),
                "sent": row.number(6),
                "exit_code": row.number(7),
                "delay_until": row.number(8),
                "last_repeat": row.number(9),
            });
            if row.number(4) != 0 {
                record["replaced_by"] = json!(row.number(4) - i64::from(FIRST_ID));
            }
            trace.push(record);
        });
        read.expect("the log is read");
    }
}

fn read_lines(path: &Path) -> Option<Vec<Value>> {
    let text = std::fs::read_to_string(path).ok()?;
    let lines = text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    Some(
        lines
            .map(|line| serde_json::from_str(line).expect("a line of JSON"))
            .collect(),
    )
}

/// In C a dimension of which nothing was stored yet has the value 0, here it has none.
fn is_same_data(expected: &Value, played: &Value) -> bool {
    let mut expected = expected.clone();
    let dimensions = expected["dims"].as_array_mut().into_iter().flatten();
    for (expected, played) in dimensions.zip(played["dims"].as_array().into_iter().flatten()) {
        if played[0] == json!("nan") && is_same(&expected[0], &json!(0)) {
            expected[0] = json!("nan");
        }
    }
    is_same(&expected, played)
}

fn as_arguments(record: &mut Value) {
    for value in record.as_object_mut().into_iter().flat_map(Map::values_mut) {
        if let Value::String(text) = value {
            let clean = |c: char| {
                if c == '$' || c.is_ascii_control() {
                    '_'
                } else {
                    c
                }
            };
            *text = text.replace('`', "'").chars().map(clean).collect();
        }
    }
}

/// C tells people again that an alert is over: after each restart, and when it has a `repeat` whenever it was raised, also if nobody
/// heard of that. We do not. Takes these messages out of a trace, and returns how many there were.
fn drop_repeated_clear(trace: &mut Vec<Value>, mut told: HashMap<u64, String>) -> usize {
    let entry_of = |record: &Value| record["e"].as_u64().expect("an entry");
    let of_kind = |kind: &'static str| {
        let of_kind = trace.iter().filter(move |record| record["r"] == kind);
        of_kind.cloned().collect::<Vec<_>>()
    };
    let entries: HashMap<u64, Value> = of_kind("entry")
        .into_iter()
        .map(|record| (entry_of(&record), record))
        .collect();
    let mut dropped = HashSet::new();
    for message in of_kind("message") {
        let entry = &entries[&entry_of(&message)];
        let status = entry["to"].as_str().expect("a status").to_owned();
        let alert = entry["a"].as_u64().expect("an alert");
        let before = told.insert(alert, status.clone());
        if status == "CLEAR" && before.is_some_and(|before| before == "CLEAR") {
            dropped.insert(entry_of(&message));
        }
    }
    trace.retain(|record| record["r"] != "message" || !dropped.contains(&entry_of(record)));
    for record in trace {
        if record["r"] == "saved" && dropped.contains(&entry_of(record)) {
            let flags = record["flags"].as_u64().expect("flags");
            record["flags"] = json!(flags & !u64::from(flags::EXEC_RUN));
            record["sent"] = json!(0);
        }
    }
    dropped.len()
}

/// Returns how many records were the same.
fn play_scenario(name: &str, repeated_clear: usize) -> usize {
    let scenarios = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../../tests/health-engine/scenarios"
    );
    let from = Path::new(scenarios).join(name);
    let directory = tempfile::tempdir().expect("a directory");
    let to = directory.path();
    std::fs::create_dir(to.join("health.d")).expect("a directory");
    std::fs::copy(from.join("alerts.conf"), to.join("health.d/alerts.conf")).expect("the alerts");
    // most scenarios have none
    let _ = std::fs::copy(from.join("netdata.conf"), to.join("netdata.conf"));

    let mut before = Before {
        database: database(Location::Memory),
        told: HashMap::new(),
    };
    if let Some(steps) = read_lines(&from.join("before.jsonl")) {
        before = Player::new(to, steps, before.database).play().1;
    }
    let steps = read_lines(&from.join("scenario.jsonl")).expect("a scenario");
    let (played, _) = Player::new(to, steps, before.database).play();
    let mut expected = read_lines(&from.join("trace.jsonl")).expect("a trace");
    let dropped = drop_repeated_clear(&mut expected, before.told);

    let (mut count, mut differences) = (0, String::new());
    // C ignores all samples from then on until the clock is there again, so its data and values say nothing about ours
    let before_set_back = |kind: &str| {
        let before = played.iter().take_while(|record| record["r"] != SET_BACK);
        before.filter(|record| record["r"] == kind).count()
    };
    for kind in COMPARED {
        let of = |trace: &[Value]| -> Vec<Value> {
            let of_kind = trace.iter().filter(|record| record["r"] == kind);
            of_kind.cloned().collect()
        };
        let (mut expected, mut played) = (of(&expected), of(&played));
        match kind {
            // the trace has the texts from before they are arguments of the script
            "message" => expected.iter_mut().for_each(as_arguments),
            // a chart that never had an alert is like one that has none any more
            "alerts" => {
                let mut known = HashSet::new();
                expected.retain(|record| {
                    let is_none = record["names"] == json!("linked:");
                    let chart = record["c"].as_u64();
                    known.contains(&chart) || !is_none && known.insert(chart)
                });
            }
            // in C a sample from before the last one, which the chart ignores, still changes the time of its dimension
            "data" => {
                let mut last = HashMap::new();
                expected.retain(|record| {
                    let updates = (record["collected"].clone(), record["collections"].clone());
                    let before = last.insert(record["c"].as_u64(), updates.clone());
                    let mut times = record["dims"].as_array().into_iter().flatten();
                    let is_late = times.any(|of| of[2].as_f64() < updates.0.as_f64());
                    !is_late || before.is_none_or(|before| before != updates)
                });
                let same = before_set_back(kind);
                if same < played.len() {
                    expected.truncate(same);
                    played.truncate(same);
                }
            }
            "state" => {
                let same = before_set_back(kind);
                let expected = expected.iter_mut().skip(same);
                for record in expected.chain(played.iter_mut().skip(same)) {
                    let record = record.as_object_mut().expect("a record");
                    record.retain(|name, _| !matches!(name.as_str(), "value" | "old_value"));
                }
            }
            _ => {}
        }
        let mut pairs = expected.iter().zip(&played).enumerate();
        if let Some((at, (expected, played))) =
            pairs.find(|(_, (a, b))| !is_same(a, b) && !(kind == "data" && is_same_data(a, b)))
        {
            differences += &format!("{kind} {at}\nexpected {expected}\nplayed   {played}\n");
        }
        if expected.len() != played.len() {
            differences += &format!("{} {kind}, not {}\n", played.len(), expected.len());
        }
        count += expected.len();
    }
    assert!(differences.is_empty(), "{name}: {differences}");
    assert_eq!(dropped, repeated_clear, "{name}");
    count
}

macro_rules! scenarios {
    ($($test:ident $name:literal $repeated_clear:literal;)*) => {
        $(
            #[test]
            fn $test() {
                assert!(play_scenario($name, $repeated_clear) > 0);
            }
        )*
    };
}

// With the number of messages of the trace that say again that an alert is over.
scenarios! {
    alert_variables "alert-variables" 0;
    attaching "attaching" 0;
    boundaries "boundaries" 0;
    changes "changes" 0;
    chart_lifecycle "chart-lifecycle" 0;
    clock "clock" 0;
    defaults "defaults" 1;
    expressions "expressions" 0;
    green_and_red "green-and-red" 0;
    idle_passes "idle-passes" 0;
    labels_of_rules "labels" 0;
    language "language" 0;
    line_ends "line-ends" 0;
    names "names" 0;
    repeat_and_silence "repeat-and-silence" 0;
    restart "restart" 4;
    silencers "silencers" 0;
    timing "timing" 0;
    two_thresholds "two-thresholds" 0;
}
