// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon that has only alerts: hosts of the model, a clock that the test moves, and scripts that are only written down.

use nd_model::{HostSpec, HostTier};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

use nd_base::DbMode;
use nd_base::{Algorithm, lock};
use nd_config::Config;
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{
    Chart, ChartSpec, DimensionSpec, Hooks, Host, HostData, Hosts, LabelSource, Labels,
    collect::{Now, Timing},
};
use nd_process::scripts::{Script, Scripts};
use nd_sqlite::{Database, Location};
use netdata_health_engine::log::{Event, State};
use serde_json::{Value, json};

use crate::{
    Clock, Health, Parts, Paths, Settings, host::Pinned, life::Changes, messages::MOST_AT_ONCE,
};

pub(super) const SECOND_US: u64 = 1_000_000;

pub(super) const FIRST_ID: u32 = 1_000_000_000;

pub(super) const NUMBERS_PER_NODE: u32 = 1_000_000;

type Loading = Box<dyn Fn(&Health) + Send + Sync>;

/// What the tests see of the inside.
#[derive(Default)]
pub(crate) struct Probe {
    /// The numbers of the alerts and entries begin here. 0: where they do in the daemon.
    pub(super) first: AtomicU32,
    pub(super) began: Mutex<Vec<Value>>,
    pub(super) entries: Mutex<Vec<(Event, State)>>,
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
struct Connected(Arc<Health>);

impl Hooks for Connected {
    fn host_changed(&self, host: &Arc<Host>) {
        self.0.host_changed(host);
    }
    fn host_archiving(&self, host: &Arc<Host>) {
        self.0.host_archiving(host);
    }
    fn host_revived(&self, host: &Arc<Host>) {
        self.0.host_revived(host);
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        self.0.chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        self.0.chart_removed(chart);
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
    pub(crate) is_script_supported: bool,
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
            is_script_supported: true,
            database: database(Location::Memory),
            page: Arc::new(()),
            cloud: Arc::new(()),
        }
    }
}

/// A host that keeps `history` samples of each dimension in `ram` mode, as the recordings have it.
pub(crate) fn host_spec<'a>(guid: &'a str, name: &'a str, history: u32) -> HostSpec<'a> {
    HostSpec {
        mode: DbMode::Ram,
        history,
        tiers: [HostTier {
            engine: Arc::new(MemTier::new(MemoryMode::Ram, history, 1)),
            grouping: 1,
        }]
        .into(),
        ..nd_model_test::host_spec(guid, name)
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
            is_script_supported,
            database,
            page,
            cloud,
        } = setup;
        let config = Config::new();
        config.load(&directory.join("netdata.conf"), true);
        config.set("health", "enable stock health configuration", "no");
        let is_script_set = config.exists("health", "script to execute on alarm");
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
        settings.is_script_supported = is_script_supported;
        if !is_script_set {
            // as the traces have it: Windows would translate it, read from the configuration
            settings.script = b"/bin/true".to_vec();
        }
        let scripts = Arc::new(Written::default());
        let hosts = Hosts::unconnected(nd_model::Settings {
            cleanup_obsolete_charts_after: 1 << 30,
            cleanup_orphan_hosts_after: cleanup_hosts_after,
            ..nd_model::Settings::default()
        });
        let health = Health::new(Parts {
            settings,
            clock: clock.clone(),
            hosts: hosts.clone(),
            database: database.clone(),
            scripts: scripts.clone(),
            page,
            cloud,
        });
        hosts
            .connect(Arc::new(Connected(health.clone())))
            .expect("the first hooks");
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
            let dimension = chart.dimension(id).expect("a known dimension");
            update.set(&dimension, *value).expect("a known dimension");
        }
        update.finish(Timing::At(at));
    }
}

pub(super) fn labels(step: &Value) -> Labels {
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

pub(super) fn integer(value: &Value) -> i64 {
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
pub(super) fn text(bytes: &[u8]) -> String {
    let mut text = String::new();
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        let of_byte = |byte: &u8| char::from_u32(0xf700 + u32::from(*byte)).expect("a character");
        text.extend(chunk.invalid().iter().map(of_byte));
    }
    text
}
