// SPDX-License-Identifier: GPL-3.0-or-later
//! Random sequences of what users, plugins, the disk and the clock do, against what must always be true.
//!
//! One thread does everything, step by step: a plugin answers and a file is written when the sequence says so, and the
//! clock moves when it says so. A seed gives the same sequence each time. `ND_DYNCFG_SEEDS=5000` runs more of them,
//! `ND_DYNCFG_SEED=17` one, and `ND_DYNCFG_TRACE=<file>` writes down what happened, to compare two versions.
//!
//! What must be true at each step:
//! - a command of a user is answered once;
//! - when a command is answered with success, the file has what the user was told, and no failed command changes a file.
//!
//! What must be true when everything that was open has ended, with a disk that works:
//! - nothing is written, waits or is busy; a job whose outcome is unknown is settled by the next command of a user.
//!   Only an Add that failed after the plugin did it leaves something, until the plugin starts again, as documented;
//! - what the daemon has in memory is what the files have, and what is offered is what has a Function;
//! - the plugin has each saved job with its settings, enabled or not as the user and the policy of the template say. A
//!   command that failed may have changed the plugin, as the documentation says: its job is left out;
//! - all of this again, without an exception, for a plugin that starts now and for a daemon that starts now.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_functions::{Access, Invocation, Provider, Responder};
use nd_plugin_proto as proto;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::daemon;
use crate::node::Action;
use crate::registration::Stage;
use crate::service::lock;
use crate::{DynCfg, message};

const TEMPLATE: &str = "test:tmpl";
const SINGLE: &str = "test:single";
/// Jobs that the plugin has from files.
const STOCK: [&str; 2] = ["s1", "s2"];
/// Names that users add; one is the name of a stock job.
const NAMES: [&str; 3] = ["a", "b", "s2"];
/// Longer than any answer is waited for.
const LONG: Duration = Duration::from_secs(31);

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % n
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }
}

type Calls = Mutex<VecDeque<(Invocation, Responder)>>;

/// A connection of the plugin: the calls that it has not read yet.
struct Connection {
    calls: Calls,
    is_open: AtomicBool,
}

impl Provider for Connection {
    fn start(&self, call: Invocation, responder: Responder) {
        if self.is_available() {
            lock(&self.calls).push_back((call, responder));
        }
    }

    fn is_available(&self) -> bool {
        self.is_open.load(Ordering::Relaxed)
    }
}

/// A job, or the single configuration, as the plugin has it.
#[derive(Clone, Debug)]
struct Job {
    settings: String,
    /// The last policy that it was told.
    on: bool,
    /// Its saved settings were refused.
    blocked: bool,
    generation: String,
    revision: u64,
    listed: bool,
}

/// A plugin that does what `src/plugins.d/DYNCFG.md` says, with the restore protocol or without.
struct Plugin {
    connection: Arc<Connection>,
    restore: bool,
    generation: u64,
    template: String,
    jobs: BTreeMap<String, Job>,
}

/// How a plugin takes a command.
#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Does,
    Refuses,
    /// It does it, and its answer is lost.
    Forgets,
}

/// What a user was told, which is what the file must have.
#[derive(Clone, Debug, Default, PartialEq)]
struct Told {
    disabled: bool,
    settings: Option<String>,
}

struct Asked {
    id: String,
    action: Action,
    settings: Option<String>,
    template: bool,
}

/// The code and the text.
type Answers = Arc<Mutex<Vec<(usize, Option<(u16, String)>)>>>;

struct World {
    rng: Rng,
    dir: TempDir,
    dyncfg: Arc<DynCfg>,
    host: Arc<nd_functions::HostFunctions>,
    runtime: tokio::runtime::Runtime,
    plugin: Plugin,
    now: Instant,
    asked: Vec<Asked>,
    answered: BTreeSet<usize>,
    answers: Answers,
    told: BTreeMap<String, Told>,
    /// The plugin may have something else than what is saved: a command on it failed.
    unsure: BTreeSet<String>,
    /// The plugin may have settings that are not saved: until it starts again.
    unsaved: BTreeSet<String>,
    trace: String,
}

/// What a user has; the daemon has less when it repeats something.
const USER: Access = Access(0xfff);

/// The configuration that a command to the plugin is about.
fn target(command: &str) -> String {
    let words: Vec<&str> = command.split(' ').collect();
    match (words[2], words.last()) {
        ("restore", Some(name)) if words.len() == 8 => job_id(name),
        ("add", _) => job_id(words[3]),
        _ => words[1].to_string(),
    }
}

fn job_id(name: &str) -> String {
    format!("{TEMPLATE}:{name}")
}

impl World {
    fn new(seed: u64) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = TempDir::new().unwrap();
        let now = Instant::now();
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let restore = rng.one_in(2);
        let (_, host, dyncfg) = runtime.block_on(async { daemon(&dir) });
        let world = Self {
            rng,
            dyncfg,
            host,
            dir,
            runtime,
            plugin: Plugin {
                connection: Arc::new(Connection {
                    calls: Mutex::default(),
                    is_open: AtomicBool::new(false),
                }),
                restore,
                generation: 0,
                template: String::new(),
                jobs: BTreeMap::new(),
            },
            now,
            asked: Vec::new(),
            answered: BTreeSet::new(),
            answers: Answers::default(),
            told: BTreeMap::new(),
            unsure: BTreeSet::new(),
            unsaved: BTreeSet::new(),
            trace: format!("seed {seed} restore {restore}\n"),
        };
        world.by_hand();
        world
    }

    fn by_hand(&self) {
        let mut state = lock(&self.dyncfg.state);
        state.writer.by_hand();
        state.clock = Some(self.now);
    }

    fn start_daemon(&mut self) {
        let (_, host, dyncfg) = self.runtime.block_on(async { daemon(&self.dir) });
        (self.host, self.dyncfg) = (host, dyncfg);
        self.by_hand();
    }

    fn note(&mut self, what: &str) {
        let _ = writeln!(self.trace, "{what}");
    }

    // ------------------------------------------------------------ the plugin

    fn line(&mut self, text: &str) {
        self.note(&format!("  line {text}"));
        let connection: Arc<dyn Provider> = self.plugin.connection.clone();
        let mut parser = proto::Parser::new(proto::Repertoire::Plugins);
        let event = parser.parse(text.as_bytes());
        let Ok(Some(proto::Event::Command(proto::Command::Config(c)))) = event else {
            panic!("not a CONFIG line: {text}: {event:?}");
        };
        let _runtime = self.runtime.enter();
        assert!(self.dyncfg.config(&c, &connection));
    }

    fn generation(&mut self) -> String {
        self.plugin.generation += 1;
        format!("g{}", self.plugin.generation)
    }

    fn create(&mut self, id: &str, source: &str, generation: &str, role: &str) {
        let kind = match id {
            TEMPLATE => "template",
            SINGLE => "single",
            _ => "job",
        };
        let cmds = match id {
            TEMPLATE => "add test enable disable restart",
            _ => "get update test enable disable restart",
        };
        let mut line = format!(
            "CONFIG {id} create accepted {kind} /collectors/test {source} 'src' '{cmds}' 0x0 0x0"
        );
        if self.plugin.restore {
            let _ = write!(line, " restore-v1 {generation} {role}");
        }
        self.line(&line);
    }

    fn stock_job(&mut self, id: &str, role: &str) {
        let generation = self.generation();
        let job = Job {
            settings: "file".to_string(),
            on: false,
            blocked: false,
            generation: generation.clone(),
            revision: 0,
            listed: true,
        };
        self.plugin.jobs.entry(id.to_string()).or_insert(job);
        self.create(id, "stock", &generation, role);
    }

    /// Another process, which knows nothing of the one before it.
    fn start_plugin(&mut self) {
        self.note("plugin starts");
        self.plugin.connection = Arc::new(Connection {
            calls: Mutex::default(),
            is_open: AtomicBool::new(true),
        });
        self.plugin.jobs.clear();
        self.unsure.clear();
        self.unsaved.clear();
        let generation = self.generation();
        self.plugin.template.clone_from(&generation);
        self.create(TEMPLATE, "internal", &generation, "template");
        self.stock_job(SINGLE, "request");
        for name in STOCK {
            self.stock_job(&job_id(name), "request");
        }
    }

    fn end_plugin(&mut self) {
        self.note("plugin ends");
        let connection = self.plugin.connection.clone();
        connection.is_open.store(false, Ordering::Relaxed);
        self.lose_answers(&connection);
    }

    /// The calls that the plugin has not answered end without an answer.
    fn lose_answers(&mut self, connection: &Connection) {
        loop {
            let call = lock(&connection.calls).pop_front();
            let Some((call, responder)) = call else {
                break;
            };
            self.doubt(&call.command);
            let _runtime = self.runtime.enter();
            drop(responder);
        }
    }

    /// The outcome of this command in the plugin is not known.
    fn doubt(&mut self, command: &str) {
        // a policy that is repeated tells nothing about settings
        if command.contains(" update ") {
            self.unsaved.insert(target(command));
        } else {
            self.unsure.insert(target(command));
        }
    }

    fn plugin_reads(&mut self) -> bool {
        let connection = self.plugin.connection.clone();
        let Some((call, responder)) = lock(&connection.calls).pop_front() else {
            return false;
        };
        let mood = match self.rng.below(12) {
            0 => Mood::Refuses,
            1 => Mood::Forgets,
            _ => Mood::Does,
        };
        self.plugin_takes(&call, responder, mood);
        true
    }

    /// Without the restore protocol, what the daemon repeats has no order against a command of a user that the plugin
    /// has not answered: the older one can be the last that the plugin gets. C has this too.
    fn is_overtaken(&self, call: &Invocation) -> bool {
        let calls = lock(&self.plugin.connection.calls);
        let id = target(&call.command);
        call.access == USER
            && calls
                .iter()
                .any(|(c, _)| c.access != USER && target(&c.command) == id)
    }

    fn plugin_takes(&mut self, call: &Invocation, responder: Responder, mood: Mood) {
        self.note(&format!(
            "  plugin gets {} {:?}",
            call.command,
            call.payload.as_deref().map(String::from_utf8_lossy)
        ));
        let settings = call
            .payload
            .as_deref()
            .map(|p| String::from_utf8_lossy(p).into_owned());
        let words: Vec<&str> = call.command.split(' ').collect();
        if mood == Mood::Refuses || !self.plugin.restore && self.is_overtaken(call) {
            self.doubt(&call.command);
        }
        let (code, after) = if self.plugin.restore {
            self.takes_restore(&words, settings, mood)
        } else {
            self.takes_plain(&words, settings, mood)
        };
        // a plugin may say what follows before it answers, or after
        // without the restore protocol a registration before the answer to an update gets the old settings again
        let late = !self.plugin.restore && words[2] == "update";
        let (before, after) = if self.rng.one_in(2) && !late {
            (after, Vec::new())
        } else {
            (Vec::new(), after)
        };
        for line in before {
            self.line(&line);
        }
        self.note(&format!("  plugin says {code} {}", mood == Mood::Forgets));
        {
            let _runtime = self.runtime.enter();
            if mood == Mood::Forgets {
                drop(responder);
            } else {
                responder.respond(message(code, "from plugin"));
            }
        }
        if mood == Mood::Forgets {
            self.doubt(&call.command);
        }
        for line in after {
            self.line(&line);
        }
    }

    fn created(id: &str, source: &str) -> String {
        format!(
            "CONFIG {id} create running {} /collectors/test {source} 'src' 'get update test enable disable restart' 0x0 0x0",
            if id == SINGLE { "single" } else { "job" }
        )
    }

    /// The answer, and the lines that go with it.
    fn takes_plain(
        &mut self,
        words: &[&str],
        settings: Option<String>,
        mood: Mood,
    ) -> (u16, Vec<String>) {
        let verb = words[2];
        if mood == Mood::Refuses {
            return (400, Vec::new());
        }
        let id = match verb {
            "add" => job_id(words[3]),
            _ => words[1].to_string(),
        };
        if verb == "add" {
            let job = Job {
                settings: settings.unwrap(),
                on: false,
                blocked: false,
                generation: String::new(),
                revision: 0,
                listed: true,
            };
            self.plugin.jobs.insert(id.clone(), job);
            return (202, vec![Self::created(&id, "dyncfg")]);
        }
        let again = self.rng.one_in(2);
        let Some(job) = self.plugin.jobs.get_mut(&id) else {
            return (404, Vec::new());
        };
        match verb {
            "update" => {
                job.settings = settings.unwrap();
                let line = Self::created(&id, "dyncfg");
                (200, Vec::from_iter(again.then_some(line)))
            }
            "enable" => {
                job.on = true;
                (200, vec![format!("CONFIG {id} status running")])
            }
            "disable" => {
                job.on = false;
                (298, Vec::new())
            }
            "remove" => {
                self.plugin.jobs.remove(&id);
                (200, vec![format!("CONFIG {id} delete")])
            }
            _ => (200, Vec::new()),
        }
    }

    fn takes_restore(
        &mut self,
        words: &[&str],
        settings: Option<String>,
        mood: Mood,
    ) -> (u16, Vec<String>) {
        if words[2] == "restore" {
            return self.takes_decision(words, settings, mood);
        }
        let (verb, tail) = (words[2], &words[words.len() - 3..]);
        assert_eq!(tail[0], "restore-v1", "{words:?}");
        let (generation, revision) = (tail[1], tail[2].parse().unwrap());
        if mood == Mood::Refuses {
            return (422, Vec::new());
        }
        if verb == "add" {
            let id = job_id(words[3]);
            if generation != self.plugin.template {
                return (503, Vec::new());
            }
            // only a stock job that it has taken off the list gives way to a new one
            if self.plugin.jobs.get(&id).is_some_and(|j| j.listed) {
                return (400, Vec::new());
            }
            let job = Job {
                settings: settings.unwrap(),
                on: false,
                blocked: false,
                generation: format!("a{revision}"),
                revision,
                listed: true,
            };
            self.plugin.jobs.insert(id.clone(), job);
            let line = Self::created(&id, "dyncfg") + &format!(" restore-v1 a{revision} added");
            return (202, vec![line]);
        }
        let id = words[1].to_string();
        let Some(job) = self.plugin.jobs.get_mut(&id) else {
            return (404, Vec::new());
        };
        if job.generation != generation || job.revision > revision {
            return (503, Vec::new());
        }
        // it orders decisions and edits; the others change nothing
        if matches!(verb, "get" | "test") {
            return (200, Vec::new());
        }
        job.revision = revision;
        let status = |s: &str| vec![format!("CONFIG {id} status {s} restore-v1 {generation}")];
        match verb {
            "update" => {
                job.settings = settings.unwrap();
                job.blocked = false;
                (202, status("running"))
            }
            "enable" => {
                job.on = true;
                (202, status("running"))
            }
            "disable" => {
                job.on = false;
                (298, status("disabled"))
            }
            "remove" => {
                self.plugin.jobs.remove(&id);
                (
                    200,
                    vec![format!("CONFIG {id} delete restore-v1 {generation}")],
                )
            }
            _ => (200, Vec::new()),
        }
    }

    fn takes_decision(
        &mut self,
        words: &[&str],
        settings: Option<String>,
        mood: Mood,
    ) -> (u16, Vec<String>) {
        let (route, generation) = (words[1], words[3]);
        let revision: u64 = words[4].parse().unwrap();
        let (policy, selection) = (words[5], words[6]);
        let by_template = words.get(7);
        let id = by_template.map_or(route.to_string(), |name| job_id(name));
        let old = self.plugin.jobs.get(&id).cloned();
        let has = if by_template.is_some() {
            generation == self.plugin.template
        } else {
            old.as_ref().is_some_and(|j| j.generation == generation)
        };
        let again = old.as_ref().is_some_and(|j| j.revision == revision);
        if !has || old.as_ref().is_some_and(|j| j.revision > revision) {
            return (503, Vec::new());
        }
        if mood == Mood::Refuses && !again {
            // the job waits, and asks again when it can go on
            let line = format!("CONFIG {id} restore-v1 {generation} {revision}");
            let lines = Vec::from_iter(by_template.map(|_| line));
            return (503, lines);
        }
        let mut job = match (&old, selection) {
            (Some(job), _) => job.clone(),
            (None, "saved" | "blocked") => Job {
                settings: String::new(),
                on: false,
                blocked: false,
                generation: String::new(),
                revision: 0,
                listed: true,
            },
            _ => return (503, Vec::new()),
        };
        job.revision = revision;
        job.blocked = selection == "blocked";
        job.on = policy == "enabled";
        if let Some(settings) = settings {
            job.settings = settings;
        }
        let mut lines = Vec::new();
        if by_template.is_some() {
            job.generation = format!("s{revision}");
            job.listed = true;
            lines.push(Self::created(&id, "dyncfg") + &format!(" restore-v1 s{revision} publish"));
        }
        let code = match (job.blocked, job.on) {
            (true, _) => 422,
            (_, true) => 202,
            (_, false) => 298,
        };
        self.plugin.jobs.insert(id, job);
        (code, lines)
    }

    /// What a plugin does by itself.
    fn plugin_acts(&mut self) {
        let ids: Vec<String> = self.plugin.jobs.keys().cloned().collect();
        if !self.plugin.connection.is_available() || ids.is_empty() {
            return;
        }
        let id = ids[self.rng.below(ids.len())].clone();
        let job = self.plugin.jobs[&id].clone();
        if !self.plugin.restore {
            let status = self.rng.pick(&["running", "failed", "incomplete"]);
            return self.line(&format!("CONFIG {id} status {status}"));
        }
        let generation = job.generation;
        let is_stock = generation.starts_with('g') && id != SINGLE;
        match self.rng.below(3) {
            0 if is_stock && job.listed => {
                self.plugin.jobs.get_mut(&id).unwrap().listed = false;
                self.line(&format!(
                    "CONFIG {id} delete restore-v1 {generation} unlist"
                ));
            }
            _ if is_stock && !job.listed => {
                let generation = self.generation();
                let job = self.plugin.jobs.get_mut(&id).unwrap();
                (job.listed, job.generation) = (true, generation.clone());
                self.create(&id, "stock", &generation, "publish");
            }
            _ => {
                let status = self.rng.pick(&["running", "failed", "incomplete"]);
                self.line(&format!(
                    "CONFIG {id} status {status} restore-v1 {generation}"
                ));
            }
        }
    }

    // ------------------------------------------------------------ the user

    fn user(&mut self) {
        let action = match self.rng.below(14) {
            0..=2 => Action::Add,
            3 | 4 => Action::Update,
            5 | 6 => Action::Disable,
            7 | 8 => Action::Enable,
            9 | 10 => Action::Remove,
            11 => Action::Get,
            12 => Action::Test,
            _ => Action::Restart,
        };
        let id = match (action, self.rng.below(5)) {
            (Action::Add, _) => job_id(self.rng.pick(&NAMES)),
            (Action::Update | Action::Remove, 0) | (_, 1) => SINGLE.to_string(),
            (_, 0) => TEMPLATE.to_string(),
            _ => job_id(self.rng.pick(&["a", "b", "s1", "s2"])),
        };
        self.command(action, &id);
    }

    fn command(&mut self, action: Action, id: &str) {
        let number = self.asked.len();
        let settings = action
            .takes_payload()
            .then(|| format!("{{\"n\":{number}}}"));
        let (route, command) = match (action, id.rsplit_once(':')) {
            (Action::Add, Some((template, name))) => (
                template.to_string(),
                format!("config {template} add {name}"),
            ),
            (Action::Test, _) if id == TEMPLATE => {
                (id.to_string(), format!("config {id} test new"))
            }
            _ => (id.to_string(), format!("config {id} {}", action.name())),
        };
        self.note(&format!("user {number}: {command} {settings:?}"));
        self.asked.push(Asked {
            id: id.to_string(),
            action,
            settings: settings.clone(),
            template: id == TEMPLATE,
        });
        let call = Invocation {
            transaction: uuid::Uuid::from_u128(number as u128 + 1),
            command,
            access: USER,
            source: "user=tester".to_string(),
            payload: settings.map(|s| s.into_bytes().into()),
            timeout_s: 30,
            cancelled: CancellationToken::new(),
        };
        let answers = self.answers.clone();
        let responder = Responder::new(move |reply| {
            let answer = reply.map(|r| (r.status, String::from_utf8_lossy(&r.body).into_owned()));
            lock(&answers).push((number, answer));
        });
        // `config <id>` while it is offered, else `config` itself
        let catch_all = !self.host.available(&format!("config {route}"));
        let _runtime = self.runtime.enter();
        self.dyncfg.clone().run(call, responder, catch_all);
    }

    // ------------------------------------------------------------ the checks

    fn on_disk(&self) -> BTreeMap<String, Told> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(self.dir.path().join("config")).unwrap() {
            let text = fs::read_to_string(entry.unwrap().path()).unwrap();
            let value = |key: &str| {
                let line = text.lines().find_map(|l| l.strip_prefix(key));
                line.unwrap().to_string()
            };
            let told = Told {
                disabled: value("user_disabled=") == "true",
                settings: text.split_once("\n---\n").map(|t| t.1.to_string()),
            };
            assert!(files.insert(value("id="), told).is_none());
        }
        files
    }

    /// Takes the answers since the last step, and compares the files with what users know.
    fn check(&mut self) {
        let answers = std::mem::take(&mut *lock(&self.answers));
        for (number, code) in answers {
            self.note(&format!("answer {number}: {code:?}"));
            assert!(self.answered.insert(number), "{number} was answered twice");
            let (code, _) = code.expect("a command was dropped");
            let asked = &self.asked[number];
            if !(200..300).contains(&code) {
                if code == 500 && !asked.template {
                    self.unsaved.insert(asked.id.clone());
                } else if code != 404 && code != 400 && !asked.template {
                    self.unsure.insert(asked.id.clone());
                }
                continue;
            }
            match asked.action {
                Action::Add | Action::Update => {
                    let told = self.told.entry(asked.id.clone()).or_default();
                    told.settings.clone_from(&asked.settings);
                    told.disabled &= asked.action != Action::Add;
                }
                Action::Enable | Action::Disable => {
                    let disabled = asked.action == Action::Disable;
                    // a policy that does not change is not saved
                    if disabled || self.told.contains_key(&asked.id) {
                        self.told.entry(asked.id.clone()).or_default().disabled = disabled;
                    }
                }
                Action::Remove => {
                    self.told.remove(&asked.id);
                    // without the restore protocol a job that is on its way to a new plugin still looks like an orphan
                    let calls = lock(&self.plugin.connection.calls);
                    if calls.iter().any(|(c, _)| target(&c.command) == asked.id) {
                        self.unsure.insert(asked.id.clone());
                    }
                }
                _ => {}
            }
        }
        assert_eq!(self.on_disk(), self.told, "files, and what users were told");
    }

    fn write(&mut self, works: bool) -> bool {
        let job = lock(&self.dyncfg.state).writer.step();
        let Some(job) = job else {
            return false;
        };
        self.note(&format!("  disk {works}"));
        let _runtime = self.runtime.enter();
        job(works);
        true
    }

    fn passes(&mut self, time: Duration) {
        self.note(&format!("time {time:?}"));
        self.now += time;
        lock(&self.dyncfg.state).clock = Some(self.now);
        // what was asked longer ago than it may take gets no answer any more
        if time >= LONG {
            let connection = self.plugin.connection.clone();
            self.lose_answers(&connection);
        }
    }

    fn event(&mut self) {
        match self.rng.below(20) {
            0..=5 => self.user(),
            6..=11 => {
                self.plugin_reads();
            }
            12..=15 => {
                let works = !self.rng.one_in(5);
                self.write(works);
            }
            16 | 17 => self.plugin_acts(),
            18 if self.rng.one_in(3) => {
                if self.plugin.connection.is_available() {
                    self.end_plugin();
                } else {
                    self.start_plugin();
                }
            }
            19 if self.rng.one_in(3) => {
                let time = [Duration::from_secs(4), LONG][self.rng.below(2)];
                self.passes(time);
            }
            _ => {}
        }
        self.check();
    }

    /// Lets everything that is open end well.
    fn settle(&mut self) {
        loop {
            let connection = self.plugin.connection.clone();
            let call = lock(&connection.calls).pop_front();
            let took = call.is_some();
            if let Some((call, responder)) = call {
                self.plugin_takes(&call, responder, Mood::Does);
            }
            let wrote = self.write(true);
            self.check();
            if !took && !wrote {
                break;
            }
        }
    }

    fn is_unsure(&self, id: &str) -> bool {
        self.unsure.contains(id) || self.unsaved.contains(id)
    }

    /// What the dashboard shows, without the times.
    fn note_tree(&mut self) {
        let json = lock(&self.dyncfg.state).tree("/", None, USER).finalize();
        let text = String::from_utf8_lossy(&json).into_owned();
        let words = text.split_inclusive([',', '{', '}']);
        let kept: String = words.filter(|w| !w.contains("ed_ut")).collect();
        self.note(&format!("tree {kept}"));
    }

    fn check_rest(&mut self, all: bool) {
        self.settle();
        self.note_tree();
        self.passes(LONG);
        let ids: Vec<String> = lock(&self.dyncfg.state).nodes.keys().cloned().collect();
        for id in &ids {
            // a command is refused while the outcome of the last one is not known, but it makes the plugin say it
            let is_busy = |w: &Self| {
                let mut state = lock(&w.dyncfg.state);
                // a job that the plugin took off the list is settled when it comes back
                state.is_busy(id) && !state.nodes[id].is_hidden()
            };
            if is_busy(self) && self.plugin.connection.is_available() {
                self.command(Action::Restart, id);
                self.settle();
                self.passes(LONG);
                // of an Add that failed after the plugin did it, a passive job stays until the plugin starts again
                let unsaved = {
                    let state = lock(&self.dyncfg.state);
                    let r = state.nodes[id].registration();
                    r.is_some_and(|r| r.stage == Stage::Adding)
                };
                assert!(
                    !is_busy(self) || unsaved && !all,
                    "{id} stays busy: {:?}",
                    lock(&self.dyncfg.state).nodes[id].protocol
                );
                // a Disable that nobody confirmed is carried out by the next decision, but not saved
                let refused_disable = lock(&self.dyncfg.state).nodes[id]
                    .registration()
                    .is_some_and(|r| r.disable_requested);
                if !unsaved && !refused_disable {
                    self.unsure.remove(id);
                }
            }
        }
        assert_eq!(
            self.answered.len(),
            self.asked.len(),
            "commands without an answer"
        );
        assert!(lock(&self.dyncfg.in_flight).is_empty());
        {
            let state = lock(&self.dyncfg.state);
            assert!(state.writing.is_empty());
            for (id, node) in &state.nodes {
                let name = format!("config {id}");
                assert_eq!(
                    node.is_available(),
                    self.host.available(&name),
                    "the Function {name}"
                );
                let has = node.saved.saves != 0;
                assert_eq!(has, self.told.contains_key(id), "{id}: {:?}", node.saved);
                if let Some(told) = self.told.get(id) {
                    let settings = node.saved.payload.as_deref();
                    let settings = settings.map(|p| String::from_utf8_lossy(p).into_owned());
                    let disabled = node.saved.user_disabled;
                    assert_eq!(&Told { disabled, settings }, told, "{id} in memory");
                }
            }
            for id in self.told.keys() {
                assert!(state.nodes.contains_key(id), "{id} is lost");
            }
        }
        if !self.plugin.connection.is_available() {
            return;
        }
        let no_policy = self.told.get(TEMPLATE).is_some_and(|t| t.disabled);
        for (id, job) in &self.plugin.jobs {
            if self.is_unsure(id) {
                continue;
            }
            let told = self.told.get(id).cloned().unwrap_or_default();
            let settings = told.settings.unwrap_or_else(|| "file".to_string());
            assert_eq!(job.settings, settings, "{id} in the plugin");
            let on = !told.disabled && (id == SINGLE || !no_policy);
            assert_eq!(job.on, on, "whether {id} runs");
            assert!(!job.blocked, "{id} is blocked");
            assert!(
                lock(&self.dyncfg.state).nodes.contains_key(id),
                "{id} is not offered"
            );
        }
        for (id, told) in &self.told {
            if told.settings.is_some() && !self.is_unsure(id) {
                assert!(
                    self.plugin.jobs.contains_key(id),
                    "the plugin does not have {id}"
                );
            }
        }
    }

    fn run(&mut self) {
        self.start_plugin();
        for _ in 0..self.rng.below(120) {
            self.event();
        }
        self.check_rest(false);
        self.end_plugin();
        self.start_plugin();
        self.check_rest(true);
        self.end_plugin();
        self.note("daemon starts");
        self.start_daemon();
        self.start_plugin();
        self.check_rest(true);
    }
}

fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

#[test]
fn random_sequences_keep_what_users_were_told() {
    let seeds = match number("ND_DYNCFG_SEED") {
        Some(one) => one..one + 1,
        None => 1..number("ND_DYNCFG_SEEDS").unwrap_or(150) + 1,
    };
    let mut traces = String::new();
    let mut failed: Vec<(u64, String)> = Vec::new();
    for seed in seeds {
        let mut world = World::new(seed);
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| world.run()));
        if let Err(reason) = ended {
            let text = reason.downcast_ref::<String>().cloned();
            world.note(&format!("FAILED: {}", text.unwrap_or_default()));
            failed.push((seed, world.trace.clone()));
        }
        traces += &world.trace;
    }
    if let Ok(file) = std::env::var("ND_DYNCFG_TRACE") {
        fs::write(file, traces).unwrap();
    }
    let seeds: Vec<u64> = failed.iter().map(|f| f.0).collect();
    if let Some((_, shortest)) = failed.iter().min_by_key(|f| f.1.len()) {
        panic!("{shortest}\nthese seeds fail: {seeds:?}");
    }
}
