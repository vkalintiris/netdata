// SPDX-License-Identifier: GPL-3.0-or-later
//! A daemon for tests: the in-memory data of nd-promql, a clock that the test moves, and notes of what the rules do.

use nd_alerts::{
    Alerts, Change, Chart, Clocks, CloudTables, Daemon, Held, Node, Options, OtherAlerts, Sender,
    Stopper, Which, page,
};
use nd_process::scripts::{Script, Scripts};
use nd_promql::fake::{Fake, FakeAgent};
use nd_sqlite::{Database, Location};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};
use tempfile::TempDir;
use uuid::Uuid;

pub const BEGIN: i64 = 1_700_000_000;
pub const LOCAL: &str = "11111111-1111-1111-1111-111111111111";
pub const WEB: &str = "22222222-2222-2222-2222-222222222222";

pub const BY_NODE: &str = "netdata_host_id, netdata_host_name";

pub fn usage() -> String {
    format!(
        r#"
groups:
  - name: disks
    interval: 10s
    rules:
      - alert: disk_usage
        expr: max by ({BY_NODE}, mount_point) (context_disk{{netdata_dimension_name="used"}})
        warning: {{above: 80, clear: 70}}
        critical: {{above: 90, clear: 80}}
        unit: "%"
        notify: sysadmin
        annotations:
          summary: "Disk {{{{ $labels.mount_point }}}} is {{{{ $value }}}}% full"
"#
    )
}

#[derive(Default)]
pub struct State {
    /// Seconds since 1970, and since the computer started.
    pub now: i64,
    pub uptime: i64,
    pub nodes: Vec<Node>,
    pub charts: HashMap<(String, String), Chart>,
    pub taken: HashSet<String>,
    pub all_disabled: bool,
    /// Names of alerts.
    pub silenced: HashSet<String>,
    /// The arguments of each script, and when it was started.
    pub scripts: Vec<(i64, Vec<String>)>,
    pub exit_code: i32,
    /// id -> (source, origin, is on)
    pub page: BTreeMap<String, (String, String, bool)>,
    pub queued: Vec<Change>,
    /// Entries that are to go to Cloud once more: (row, entry).
    pub resent: Vec<(i64, i64)>,
    /// Cloud takes nothing now.
    pub is_cloud_away: bool,
    /// Scripts go on until this is false.
    pub are_scripts_held: Arc<AtomicBool>,
    /// Once: stops the run at its next look at the data, and lets the scripts end then.
    pub stop_in_run: Option<Stopper>,
    /// Stops when so many scripts were started.
    pub stop_at_scripts: Option<(usize, Stopper)>,
    /// A question for this chart panics.
    pub panic_at_chart: Option<String>,
}

/// What the daemon and the test both see.
pub type Shared = Rc<RefCell<State>>;

pub struct TestDaemon {
    state: Shared,
    agent: FakeAgent,
    meta: Option<Rc<Database>>,
}

struct Done(i32, Arc<AtomicBool>);

impl Script for Done {
    fn result(&mut self) -> Option<i32> {
        (!self.1.load(Relaxed)).then_some(self.0)
    }
}

/// The words of a line as the shell would see them.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = None::<String>;
    let mut chars = line.chars();
    while let Some(next) = chars.next() {
        match next {
            ' ' => words.extend(word.take()),
            '\'' => word
                .get_or_insert_default()
                .extend(chars.by_ref().take_while(|c| *c != '\'')),
            '\\' => word.get_or_insert_default().extend(chars.next()),
            other => word.get_or_insert_default().push(other),
        }
    }
    words.extend(word);
    words
}

impl Scripts for TestDaemon {
    fn start(&self, line: &[u8]) -> Option<Box<dyn Script>> {
        let mut state = self.state.borrow_mut();
        let now = state.now;
        let words = words(&String::from_utf8_lossy(line));
        state.scripts.push((now, words));
        if let Some((count, stopper)) = &state.stop_at_scripts
            && state.scripts.len() >= *count
        {
            stopper.interrupt();
        }
        Some(Box::new(Done(
            state.exit_code,
            state.are_scripts_held.clone(),
        )))
    }
}

impl page::Page for TestDaemon {
    fn list(&self, id: &str, source: &str, origin: page::Origin, is_on: bool) {
        let entry = (source.to_owned(), format!("{origin:?}"), is_on);
        self.state.borrow_mut().page.insert(id.to_owned(), entry);
    }

    fn list_place(&self) {}

    fn is_listed(&self, id: &str) -> bool {
        self.state.borrow().page.contains_key(id)
    }

    fn unlist(&self, id: &str) {
        self.state.borrow_mut().page.remove(id);
    }

    fn show(&self, id: &str, is_on: bool) {
        if let Some(entry) = self.state.borrow_mut().page.get_mut(id) {
            entry.2 = is_on;
        }
    }

    fn can_store(&self, id: &str) -> bool {
        id.len() < 200
    }
}

impl CloudTables for TestDaemon {
    fn database(&self) -> &Database {
        self.meta.as_deref().expect("a database")
    }

    fn hold(&self) -> Box<dyn Held + '_> {
        Box::new(())
    }

    fn queue_change(&self, _node: &Uuid, change: &Change) {
        self.state.borrow_mut().queued.push(*change);
    }

    fn send_again(&self, _node: &Uuid, row: i64, entry: i64) {
        self.state.borrow_mut().resent.push((row, entry));
    }

    fn is_listening(&self, _node: &Uuid) -> bool {
        !self.state.borrow().is_cloud_away
    }
}

impl Daemon for TestDaemon {
    type Catalogue = FakeAgent;
    type Pages = FakeAgent;

    fn catalogue(&self) -> &FakeAgent {
        &self.agent
    }

    fn pages(&self) -> &FakeAgent {
        let mut state = self.state.borrow_mut();
        if let Some(stopper) = state.stop_in_run.take() {
            stopper.interrupt();
            state.are_scripts_held.store(false, Relaxed);
        }
        &self.agent
    }

    fn clocks(&self) -> Clocks {
        let state = self.state.borrow();
        Clocks {
            time_of_day: state.now as u64 * 1_000_000,
            uptime: state.uptime as u64 * 1_000_000,
        }
    }

    fn nodes(&self, _time_ms: i64) -> Option<Vec<Node>> {
        Some(self.state.borrow().nodes.clone())
    }

    fn chart(&self, node: &str, chart: &str) -> Option<Chart> {
        let state = self.state.borrow();
        let is_broken = state.panic_at_chart.as_deref() == Some(chart);
        assert!(!is_broken, "a defect that the test asked for");
        state
            .charts
            .get(&(node.to_owned(), chart.to_owned()))
            .copied()
    }

    fn is_taken(&self, name: &str) -> Option<bool> {
        Some(self.state.borrow().taken.contains(name))
    }

    fn are_all_disabled(&self) -> bool {
        self.state.borrow().all_disabled
    }

    fn is_silenced(&self, _node: &str, alert: &str, _chart: &str, _context: &str) -> bool {
        self.state.borrow().silenced.contains(alert)
    }

    fn sender(&self, _node: &str) -> Sender {
        Sender {
            script: "/bin/true".into(),
            registry_hostname: "local".into(),
            machine_guid: LOCAL.into(),
            own_registry_hostname: "local".into(),
            editor: "sudo /etc/netdata/edit-config".into(),
        }
    }

    fn scripts(&self) -> &dyn Scripts {
        self
    }

    fn page(&self) -> &dyn page::Page {
        self
    }

    fn cloud(&self) -> Option<&dyn CloudTables> {
        self.meta.as_ref().map(|_| self as &dyn CloudTables)
    }
}

pub fn node(guid: &str, name: &str) -> Node {
    Node {
        guid: guid.into(),
        name: name.into(),
        has_health: true,
        runs: true,
        online_since_ms: Some(0),
        is_in_cloud: false,
    }
}

/// A transition as the log of the dashboard shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Told {
    pub alert: String,
    pub chart: String,
    pub node: [u8; 16],
    /// Seconds after [`BEGIN`].
    pub at: i64,
    pub from: String,
    pub to: String,
    pub value: Option<f64>,
    pub summary: String,
    pub info: String,
}

fn status(number: i32) -> String {
    let name = match number {
        1 => "Clear",
        3 => "Warning",
        4 => "Critical",
        _ => "other",
    };
    name.into()
}

struct Series {
    chart: (String, String),
    mount: String,
    samples: Vec<(i64, Option<f64>)>,
}

/// One story: a daemon that can be stopped and started again, over the same directories and data.
pub struct Sim {
    pub root: TempDir,
    pub state: Shared,
    pub fake: Fake,
    pub meta: Option<Rc<Database>>,
    pub pause: i32,
    pub alerts: Alerts<TestDaemon>,
    series: Vec<Series>,
}

fn options(root: &TempDir, pause: i32) -> Options {
    Options {
        user_directory: root.path().join("alerts.d"),
        stock_directory: Some(root.path().join("stock")),
        cache_directory: root.path().join("cache"),
        default_recipient: "root".into(),
        is_summary_used: true,
        script_time_limit: Some(Duration::from_secs(120)),
        log_retention: Duration::from_secs(5 * 86400),
        pause_after_sleep: pause,
        promql: nd_promql::Settings {
            lookback_ms: 300_000,
            subquery_step_ms: 60_000,
            experimental_functions: false,
            binary_fill_modifiers: false,
            extended_range_selectors: false,
            start_timestamps: false,
            delayed_name_removal: false,
            pin_window_pages: false,
        },
        sqlite: nd_sqlite::Settings::default(),
        sqlite_counters: Default::default(),
    }
}

/// The disk `/` of this node, and rules that are loaded.
pub fn disk(text: &str) -> Sim {
    let mut sim = Sim::new(text);
    sim.chart(LOCAL, "disk.root", "/");
    sim.load();
    sim
}

impl Sim {
    /// With one file of rules, not yet loaded.
    pub fn new(text: &str) -> Self {
        Self::with_cloud(text, false)
    }

    pub fn with_cloud(text: &str, has_cloud: bool) -> Self {
        let root = TempDir::new().unwrap();
        for directory in ["alerts.d", "stock", "cache"] {
            fs::create_dir(root.path().join(directory)).unwrap();
        }
        fs::write(root.path().join("alerts.d/a.yaml"), text).unwrap();
        let fake = Fake::start();
        fake.host(LOCAL).set_name("local");
        let state = Shared::default();
        {
            let mut state = state.borrow_mut();
            state.now = BEGIN;
            state.uptime = 100;
            state.nodes = vec![node(LOCAL, "local")];
        }
        let meta = has_cloud.then(|| {
            let location = Location::Memory;
            let config = nd_sqlite::Config::new(location, nd_sqlite::Settings::default());
            Rc::new(nd_sqlite::open_meta(&config).unwrap())
        });
        let daemon = TestDaemon {
            state: state.clone(),
            agent: fake.agent(),
            meta: meta.clone(),
        };
        let alerts = Alerts::new(daemon, options(&root, 0));
        Self {
            root,
            state,
            fake,
            meta,
            pause: 0,
            alerts,
            series: Vec::new(),
        }
    }

    /// From now on every query takes too long, and runs apart from the others.
    pub fn run_slow_apart(&mut self) {
        let alerts = std::mem::replace(&mut self.alerts, Sim::new("groups: []").alerts);
        self.alerts = alerts.run_slow_apart(Duration::ZERO);
    }

    /// A story in which the one alert of `text`, a disk at 95%, was raised and told.
    pub fn with_a_full_disk(text: &str) -> Self {
        let mut sim = Self::new(text);
        sim.chart(LOCAL, "disk.root", "/");
        sim.load();
        sim.run(30, &[(LOCAL, "disk.root", 95.0)]);
        assert_eq!(sim.messages().len(), 1);
        sim
    }

    /// The status of each message that was sent.
    pub fn statuses(&self) -> Vec<String> {
        let messages = self.messages().into_iter();
        messages.map(|message| message["status"].clone()).collect()
    }

    /// Reads the files. The thread of the rules looks at once.
    pub fn load(&self) -> Vec<String> {
        let problems = self.alerts.load();
        self.alerts.replay_ended();
        self.alerts.tick();
        problems
    }

    /// The daemon ends, at once or in order, and another one starts.
    pub fn restart(&mut self, is_crash: bool) {
        self.restart_with(is_crash, &[]);
    }

    /// With what the dynamic configuration stored and gives back: (command, id, added, payload).
    pub fn restart_with(&mut self, is_crash: bool, saved: &[(page::Command, &str, &str, &str)]) {
        self.start_again(is_crash);
        self.give_back(saved);
        self.alerts.replay_ended();
        self.alerts.tick();
    }

    /// The next daemon, up to where the dynamic configuration gives back what it saved.
    pub fn start_again(&mut self, is_crash: bool) {
        if !is_crash {
            self.alerts.stop();
        }
        self.state.borrow_mut().page.clear();
        let daemon = TestDaemon {
            state: self.state.clone(),
            agent: self.fake.agent(),
            meta: self.meta.clone(),
        };
        let options = options(&self.root, self.pause);
        self.alerts = Alerts::new(daemon, options);
        // as the thread of the rules does when it starts
        self.alerts.pause();
        self.alerts.load();
    }

    pub fn give_back(&self, saved: &[(page::Command, &str, &str, &str)]) {
        for &(command, id, added, payload) in saved {
            let answer = self.alerts.configure(&page::Request {
                command,
                id,
                added,
                payload,
                source: "user=test",
                is_saved: true,
            });
            assert!(answer.status < 300, "{answer:?}");
        }
    }

    pub fn file(&self, name: &str, text: Option<&str>) {
        let path: PathBuf = self.root.path().join("alerts.d").join(name);
        match text {
            Some(text) => fs::write(path, text).unwrap(),
            None => fs::remove_file(path).unwrap(),
        }
    }

    pub fn add_node(&self, guid: &str, name: &str) {
        self.fake.host(guid).set_name(name);
        self.state.borrow_mut().nodes.push(node(guid, name));
    }

    /// A chart of `context.disk` with the dimension `used`.
    pub fn chart(&mut self, node: &str, id: &str, mount: &str) {
        let instance = self.fake.host(node).context("context.disk").instance(id);
        instance.set_labels(&[("mount_point", mount)]);
        instance.metric("used");
        let chart = (node.to_owned(), id.to_owned());
        let info = Chart {
            is_obsolete: false,
            every_ms: 1000,
            last_ms: 0,
        };
        self.state.borrow_mut().charts.insert(chart.clone(), info);
        self.series.push(Series {
            chart,
            mount: mount.into(),
            samples: Vec::new(),
        });
    }

    /// `count` charts with one value, of now. Much faster than [`chart`](Self::chart) for thousands.
    pub fn many_charts(&mut self, count: usize, value: f64) {
        let now = self.state.borrow().now;
        let mut state = self.state.borrow_mut();
        let context = self.fake.host(LOCAL).context("context.disk");
        for number in 0..count {
            let id = format!("disk.{number}");
            let instance = context.instance(&id);
            instance.set_labels(&[("mount_point", &format!("/{number}"))]);
            instance.metric("used").set_samples(&[(now, Some(value))]);
            let info = Chart {
                is_obsolete: false,
                every_ms: 1000,
                last_ms: now * 1000,
            };
            state.charts.insert((LOCAL.to_owned(), id), info);
        }
    }

    pub fn obsolete(&self, node: &str, id: &str) {
        let chart = (node.to_owned(), id.to_owned());
        if let Some(chart) = self.state.borrow_mut().charts.get_mut(&chart) {
            chart.is_obsolete = true;
        }
    }

    /// Runs the daemon for so many seconds; each second the named charts get a value.
    pub fn run(&mut self, seconds: i64, values: &[(&str, &str, f64)]) {
        for _ in 0..seconds {
            let now = {
                let mut state = self.state.borrow_mut();
                state.now += 1;
                state.uptime += 1;
                state.now
            };
            for &(node, id, value) in values {
                let series = self.series.iter_mut();
                let series = series
                    .into_iter()
                    .find(|series| series.chart.0 == node && series.chart.1 == id)
                    .expect("a chart");
                series.samples.retain(|sample| sample.0 < now);
                series.samples.push((now, Some(value)));
                let instance = self.fake.host(node).context("context.disk").instance(id);
                instance.set_labels(&[("mount_point", &series.mount)]);
                instance.metric("used").set_samples(&series.samples);
                let mut state = self.state.borrow_mut();
                let chart = state.charts.get_mut(&series.chart).expect("a chart");
                chart.last_ms = now * 1000;
            }
            self.settle(now);
            self.alerts.tick();
        }
    }

    /// As C settles a chart: while it is collected, two intervals of its samples may still come; 30 s later nothing
    /// does.
    fn settle(&self, now: i64) {
        for series in &self.series {
            let (node, id) = &series.chart;
            let is_obsolete = self.state.borrow().charts[&series.chart].is_obsolete;
            let Some(&(last, _)) = series.samples.last() else {
                continue;
            };
            let settled = match is_obsolete || now - last > 2 + 30 {
                true => i64::MAX,
                false => last - 2,
            };
            let instance = self.fake.host(node).context("context.disk").instance(id);
            instance.set_settled(settled);
        }
    }

    /// The computer sleeps, or somebody sets the clock.
    pub fn suspend(&self, seconds: i64) {
        self.state.borrow_mut().now += seconds;
    }

    /// The transitions of all nodes, the oldest first.
    pub fn log(&self) -> Vec<Told> {
        let guids = self.state.borrow();
        let nodes = guids.nodes.iter();
        let nodes = nodes.map(|node| Uuid::parse_str(&node.guid).unwrap().into_bytes());
        let which = Which::Of {
            nodes: nodes.collect(),
            after: 0,
            before: i64::from(u32::MAX),
        };
        drop(guids);
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let mut found = Vec::new();
        self.alerts.transitions(&which, &|| true, &mut |one| {
            found.push(Told {
                alert: text(&one.name),
                chart: text(&one.chart),
                node: one.node,
                at: one.when - BEGIN,
                from: status(one.old_status),
                to: status(one.status),
                value: one.value,
                summary: text(&one.summary),
                info: text(&one.info),
            });
        });
        found.reverse();
        found
    }

    /// (chart, old status, status) of each transition.
    pub fn changes(&self) -> Vec<(String, String, String)> {
        let log = self.log().into_iter();
        log.map(|one| (one.chart, one.from, one.to)).collect()
    }

    pub fn to(&self) -> Vec<String> {
        self.log().into_iter().map(|one| one.to).collect()
    }

    /// The arguments of the scripts, by the names of `alarm-notify.sh`.
    pub fn messages(&self) -> Vec<HashMap<&'static str, String>> {
        const NAMES: &str = "roles host unique_id alarm_id event_id when name chart status old_status value old_value src \
            duration raised_for units info value_string old_value_string expression labels warnings criticals \
            other_warnings other_criticals class edit guid transition_id summary context component type";
        let state = self.state.borrow();
        let messages = state.scripts.iter().map(|(at, words)| {
            assert_eq!(words[0], "exec");
            assert_eq!(words.last().map(String::as_str), Some(">/dev/null"));
            let arguments = &words[2..words.len() - 1];
            assert_eq!(
                arguments.len(),
                NAMES.split_whitespace().count(),
                "{words:?}"
            );
            let mut message: HashMap<_, _> = NAMES
                .split_whitespace()
                .zip(arguments.iter().cloned())
                .collect();
            message.insert("sent", (at - BEGIN).to_string());
            message
        });
        messages.collect()
    }

    pub fn ask(
        &self,
        command: page::Command,
        id: &str,
        added: &str,
        payload: &str,
    ) -> page::Answer {
        self.alerts.configure(&page::Request {
            command,
            id,
            added,
            payload,
            source: "user=test",
            is_saved: false,
        })
    }
}
