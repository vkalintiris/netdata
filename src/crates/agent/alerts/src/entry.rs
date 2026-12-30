// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/entry.rs at 5e09cda807. Changed: one value in place of the statics, the daemon behind
// [`Daemon`], no lifetimes of C.
//! The rules as one value, their runs and their thread.
use crate::{
    Daemon, Figures, Options,
    cloud::Cloud,
    config::{self, Answer, Changes, Command, Config, DEFAULT_INTERVAL_MS, Listed},
    database,
    definition::{Definition, text_of},
    figures::Counters,
    files::{Files, Found},
    log::{self, OtherAlerts, Sums, Which, status_of},
    mail::Mails,
    nodes::{Named, Node, Nodes},
    page::{self, ACCEPTED_BUT_OFF, BUSY, Form, OK, REFUSED, ROOT},
    place::{self, LOOK_BACK, Place, Series},
    post::{self, Raised, Script},
    prometheus::{self, Data as Listing, Endpoint, Filter},
    published::{Published, refusal},
    readers::Shelf,
    schedule::{Look, Schedule, next_second_ms, until_next_look},
    slow,
    store::{News, Past, State as Stored, Store},
    transition::{Origin, Shown, Transition},
    trial::Trial,
};
use netdata_alert_rules::{
    engine::{Alert, Data, Described, Engine, Message, Saved},
    file::Rule,
    query::{Labels, Query, Row},
    settings::Level,
};
use netdata_health_engine::{
    answers::{definition, history, list},
    log::FIRST_OF_ALERTS_D,
};
use netdata_promql_engine::{
    EngineOptions,
    storage::{Cancellation, Control},
};
use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::Path,
    rc::Rc,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The longest time of one query. All rules wait for it, unless [`Alerts::run_slow_apart`] was called and its rule runs often.
const QUERY_TIME: Duration = Duration::from_secs(30);
/// How long the end of the daemon waits for messages on their way. Those that need longer are sent again after the start.
const LAST_MESSAGES: Duration = Duration::from_secs(1);
/// How long the trial of a change may take, and twice that when its last query is slow.
const TRIAL_TIME: Duration = Duration::from_secs(5);
/// When there are no rules and the disk does not work: how long until the files are stored again.
const SAVE_AGAIN_MS: i64 = 10_000;
/// How long the first run waits for a database that cannot be read, so that nobody is told again what is in it.
const DATABASE_WAIT_US: u64 = 60_000_000;
/// How often the thread looks for a script that ended, while some are on their way.
const SENDING: Duration = Duration::from_millis(10);
/// A rule that panicked is tried again after a pause, five times longer at each panic, so often.
const RETRIES: u32 = 3;
const FIRST_RETRY_US: u64 = 60_000_000;
/// After so long the log says that nobody called [`Alerts::replay_ended`].
const REPLAY_PATIENCE_US: u64 = 60_000_000;
/// How long the thread waits while the daemon is not ready.
const NOT_READY: Duration = Duration::from_millis(15);

const DEFECT: &str = "a defect stopped the alert rules, until the files are loaded again";

/// The alerts of `alerts.d`. The daemon makes one and calls [`load`](Self::load). It has a thread call
/// [`run`](Self::run), and calls [`replay_ended`](Self::replay_ended) once the dynamic configuration has given back all
/// that it saved: no rule runs before.
pub struct Alerts<D: Daemon> {
    daemon: D,
    options: Options,
    database: Arc<database::Alerts>,
    /// The engine and all that a run changes. None before the first load, and after a defect or the end.
    state: Mutex<Option<State>>,
    /// The changes of the dashboard, which do not wait for a run.
    config: Mutex<Config>,
    shelf: Shelf,
    schedule: Schedule,
    /// One load at a time, so that what was read last is used last.
    reading: Mutex<()>,
    /// One trial of a change at a time.
    trying: Mutex<()>,
    /// The daemon ends: queries are stopped.
    stopping: Cancellation,
    /// Wakes the thread.
    wake: (Mutex<()>, Condvar),
    /// The dynamic configuration has given back what it saved.
    is_replayed: AtomicBool,
    slow: slow::Queries,
    /// How long the rules wait for one of their queries before it runs apart. None: until its end.
    patience: Option<Duration>,
    /// Since when the rules wait for that, by the uptime, until the log has said so.
    waits_since: Mutex<Option<u64>>,
    pub(crate) counters: Counters,
}

struct State {
    files: Files,
    engine: Engine,
    store: Store,
    mails: Mails<Script<'static>>,
    /// The rules that do not run, because an alert of `health.d` has their name.
    refused: BTreeSet<String>,
    /// What is known of each alert besides its state, by its number.
    shown: HashMap<u32, Shown>,
    /// The problems of the rules, as they were told.
    problems: BTreeSet<String>,
    /// The rules are other ones than at the last run.
    has_new_rules: bool,
    /// The last error of each rule whose query runs apart, for the runs that have no new answer.
    errors: HashMap<slow::Reader, String>,
    /// By the number of an alert whose value is of a query that ran apart: the run that judged it, and when it was asked.
    asked: HashMap<u32, (i64, i64)>,
    /// The changes of the dashboard that are in use, without their rules, which are in `files`.
    changes: Changes,
    /// The alerts as the last run left them.
    published: Arc<Published>,
    cloud: Cloud,
    /// The raised alerts after the last run, which each message lists.
    raised: Raised,
    /// Since when, by the uptime, the database cannot be read. Nothing runs and nothing is stored meanwhile.
    unread_since: Option<u64>,
    /// The end of the daemon stopped a run halfway: the engine is not to be stored.
    is_interrupted: bool,
    /// Rules that panicked, by name and query, and do not run now.
    defective: BTreeSet<(String, String)>,
    /// How often each panicked since the files were loaded, and from which uptime it is tried again.
    panics: BTreeMap<(String, String), (u32, u64)>,
    /// What the database had, while the dynamic configuration still gives back its rules: the first run starts from it,
    /// and nothing is stored before.
    loaded: Option<Saved>,
    /// The time off is still to be noted, when the database can be read.
    was_away: bool,
}

/// Stops the queries of a run from any thread, without a wait for it. [`OtherAlerts::stop`] still stores.
#[derive(Clone, Debug)]
pub struct Stopper(Cancellation);

impl Stopper {
    pub fn interrupt(&self) {
        self.0.cancel();
    }
}

/// Something in the rules is wrong.
fn tell_problem(text: &str) {
    tracing::error!(source = "health", "ALERT RULES: {text}");
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn full_id(id: &str) -> String {
    format!("{ROOT}:{id}")
}

impl<T: Daemon> post::Daemon for T {
    fn is_silenced(&self, node: &str, alert: &str, chart: &str, context: &str) -> bool {
        Daemon::is_silenced(self, node, alert, chart, context)
    }

    fn sender(&self, node: &str) -> crate::Sender {
        Daemon::sender(self, node)
    }

    fn scripts(&self) -> &dyn crate::Scripts {
        Daemon::scripts(self)
    }
}

impl<D: Daemon> Alerts<D> {
    /// Nothing is read yet.
    pub fn new(daemon: D, options: Options) -> Self {
        let database = database::Alerts::new(
            &options.cache_directory,
            options.sqlite.clone(),
            options.sqlite_counters.clone(),
        );
        Self {
            daemon,
            database: Arc::new(database),
            options,
            state: Mutex::default(),
            config: Mutex::new(Config::new()),
            shelf: Shelf::default(),
            schedule: Schedule::new(),
            reading: Mutex::default(),
            trying: Mutex::default(),
            stopping: Cancellation::default(),
            wake: Default::default(),
            is_replayed: AtomicBool::new(false),
            slow: slow::Queries::default(),
            patience: None,
            waits_since: Mutex::default(),
            counters: Counters::default(),
        }
    }

    /// A query of a rule that takes longer than this runs apart from the others from then on: threads have to call
    /// [`run_slow`](Self::run_slow). Its rule judges each answer of these once, and its alerts stay as they are between them.
    pub fn run_slow_apart(self, patience: Duration) -> Self {
        Self {
            patience: Some(patience),
            ..self
        }
    }

    /// Runs the queries that take long, until the end of the daemon. For a few threads.
    pub fn run_slow(&self) {
        while self.answer_slow() {}
    }

    /// Waits for the next of these queries, and runs it. False when the daemon ends.
    pub fn answer_slow(&self) -> bool {
        self.slow.answer_next(|text, offset_ms| {
            let time_ms = self.now_ms();
            let ask = || {
                let Some(nodes) = self.read_nodes(time_ms) else {
                    return Err("the daemon ends".into());
                };
                let query = Query::new(text, self.engine_options())?;
                let reads = |guid: &[u8]| nodes.runs(guid);
                World::new(self, &reads, &nodes).ask(&query, time_ms - offset_ms, QUERY_TIME)
            };
            (ask(), time_ms)
        })
    }

    /// Ends [`run_slow`](Self::run_slow), without a wait for it.
    pub fn stop_slow(&self) {
        self.stopping.cancel();
        self.slow.stop();
    }

    pub fn daemon(&self) -> &D {
        &self.daemon
    }

    fn is_stopping(&self) -> bool {
        self.stopping.flag().load(Ordering::Acquire)
    }

    fn uptime(&self) -> u64 {
        self.daemon.clocks().uptime
    }

    /// The dynamic configuration has given back all that it saved, with [`configure`](Self::configure). The first run
    /// waits for this call: without the rules of the user, their raised alerts would be told as ended, and raised again.
    pub fn replay_ended(&self) {
        self.is_replayed.store(true, Ordering::Release);
        self.schedule.run_soon();
    }

    /// For a daemon that ends, to stop a run before [`OtherAlerts::stop`] waits for it.
    pub fn stopper(&self) -> Stopper {
        Stopper(self.stopping.clone())
    }

    /// Whether the rules still wait for [`replay_ended`](Self::replay_ended). It says so once when that takes long.
    fn awaits_replay(&self) -> bool {
        if self.is_replayed.load(Ordering::Acquire) {
            return false;
        }
        let mut since = lock(&self.waits_since);
        if since.is_some_and(|since| self.uptime().saturating_sub(since) >= REPLAY_PATIENCE_US) {
            *since = None;
            tell_problem(
                "no rule runs: the dynamic configuration has not ended to give back what it saved",
            );
        }
        true
    }

    fn engine_options(&self) -> EngineOptions {
        EngineOptions::from(self.options.promql)
    }

    fn now_ms(&self) -> i64 {
        ms_of(self.daemon.clocks().time_of_day)
    }

    /// Runs `operation` on the state. After a panic the alerts can be wrong, so the rules stop; when the files are loaded
    /// again, they go on from what is in the database.
    fn contain<R>(&self, operation: impl FnOnce(&mut Option<State>) -> R) -> Option<R> {
        let mut state = lock(&self.state);
        let result = catch_unwind(AssertUnwindSafe(|| operation(&mut state)));
        if result.is_err() {
            self.end_after_defect(&mut state);
        }
        result.ok()
    }

    fn end_after_defect(&self, state: &mut Option<State>) {
        *state = None;
        self.shelf.clear();
        tell_problem(DEFECT);
    }

    /// Reads the rule files, at the start and whenever they changed. The rules go on with their alerts, at the start with
    /// those in the database. Returns all that is wrong, a line for each problem, which the log has already.
    pub fn load(&self) -> Vec<String> {
        if self.is_stopping() {
            return Vec::new();
        }
        let problems = RefCell::default();
        let tell = |text: &str| {
            tell_problem(text);
            Vec::push(&mut problems.borrow_mut(), text.to_owned());
        };
        let _reading = lock(&self.reading);
        // not under the lock of the state: a slow disk would hold up all rules
        let found = self.find_files();
        let is_done = self.contain(|current| {
            let (mut state, saved) = match current.take() {
                Some(mut state) => {
                    let loaded = state.loaded.take();
                    let saved = loaded.unwrap_or_else(|| state.engine.save());
                    state.defective.clear();
                    state.panics.clear();
                    (state, saved)
                }
                None => {
                    let mut store = Store::new(self.database.clone());
                    let past = store.load(tell);
                    let unread_since = past.is_none().then(|| self.uptime());
                    if unread_since.is_some() {
                        tell("alerts.db cannot be read. No rule runs until it can, for a minute at most");
                    }
                    let (mut state, saved) = self.restore(store, past.unwrap_or_default());
                    state.unread_since = unread_since;
                    (state, saved)
                }
            };
            self.take_files(&mut state, found, saved, tell);
            *current = Some(state);
        });
        lock(&self.waits_since).get_or_insert_with(|| self.uptime());
        let mut problems = problems.into_inner();
        if is_done.is_none() {
            problems.push(DEFECT.into());
        }
        self.schedule.run_soon();
        problems
    }

    fn find_files(&self) -> Found {
        let stock = self.options.stock_directory.as_deref();
        Found::read(&self.options.user_directory, stock, self.engine_options())
    }

    fn take_files(&self, state: &mut State, found: Found, saved: Saved, tell: impl Fn(&str)) {
        let options = self.engine_options();
        state.store.retention_ms =
            i64::try_from(self.options.log_retention.as_millis()).unwrap_or(i64::MAX);
        state.store.has_files = false;
        for problem in state.files.take(found) {
            tell(&problem);
        }
        self.list_all(&state.files, options);
        // Before the changes are taken: they have all rules of the dashboard only after this.
        let is_replayed = self.is_replayed.load(Ordering::Acquire);
        self.take_changes(state);
        let taken = self.taken(state);
        state.refused.clear();
        state.loaded = (!is_replayed).then(|| saved.clone());
        state.start(taken, saved, &tell);
        for problem in state.engine.override_problems() {
            tell(&problem);
        }
        self.publish(state);
    }

    /// A state with what an earlier daemon left, before the files are read.
    fn restore(&self, store: Store, past: Past) -> (State, Saved) {
        let state = State {
            files: Files::restore(past.files, self.engine_options()),
            engine: Engine::new(
                Vec::new(),
                Vec::new(),
                DEFAULT_INTERVAL_MS,
                Saved::default(),
            ),
            store,
            mails: Mails::new(past.mails),
            refused: BTreeSet::new(),
            shown: past.shown,
            problems: BTreeSet::new(),
            has_new_rules: true,
            errors: HashMap::new(),
            asked: HashMap::new(),
            changes: Changes::default(),
            published: Arc::default(),
            cloud: Cloud::default(),
            raised: Raised::default(),
            unread_since: None,
            is_interrupted: false,
            defective: BTreeSet::new(),
            panics: BTreeMap::new(),
            loaded: None,
            was_away: false,
        };
        // any of the first half of its numbers
        let (random, _) = Uuid::new_v4().as_u64_pair();
        let new = Saved::starting_at(FIRST_OF_ALERTS_D | (random >> 34) as u32);
        (state, past.saved.unwrap_or(new))
    }

    /// Tries again to read the database that could not be read at the start. Whether the rules still wait for it.
    fn awaits_database(&self, state: &mut State) -> bool {
        let Some(since) = state.unread_since else {
            return false;
        };
        match state.store.load(tell_problem) {
            Some(past) => {
                let store = std::mem::replace(&mut state.store, Store::new(self.database.clone()));
                let (mut read, saved) = self.restore(store, past);
                self.take_files(&mut read, self.find_files(), saved, tell_problem);
                if state.was_away {
                    read.engine.after_outage(self.now_ms());
                }
                *state = read;
                false
            }
            None if self.uptime().saturating_sub(since) < DATABASE_WAIT_US => true,
            None => {
                tell_problem(
                    "alerts.db still cannot be read. The rules run without it, and what it has is kept apart",
                );
                state.store.give_up();
                state.unread_since = None;
                false
            }
        }
    }

    /// Tells the dynamic configuration of the alerts in the files. It calls back with what the user changed, now and in an
    /// earlier daemon, and [`configure`](Self::configure) takes that.
    fn list_all(&self, files: &Files, options: EngineOptions) {
        let gone = lock(&self.config).set_files(files, options);
        let page = self.daemon.page();
        for name in gone {
            page.unlist(&full_id(&config::to_id(&name)));
        }
        page.list_place();
        let listed = lock(&self.config).listed();
        for one in &listed {
            self.list(one);
        }
    }

    fn list(&self, one: &Listed) {
        let id = full_id(&config::to_id(&one.name));
        // also one that is off: the dynamic configuration would take that for the user's wish at the next start
        self.daemon.page().list(&id, &one.source, one.origin, true);
    }

    /// What a user wants of the alerts on the dashboard. It never waits for a run.
    pub fn configure(&self, request: &page::Request<'_>) -> page::Answer {
        let Some(rest) = request.id.strip_prefix(ROOT) else {
            return page::message(REFUSED, "this is not the id of an alert");
        };
        let alert = rest.strip_prefix(':').unwrap_or_default();
        // the last part of the id in the dynamic configuration
        let id = if alert.is_empty() {
            request.added
        } else {
            alert
        };
        let is_stored = matches!(
            request.command,
            page::Command::Add
                | page::Command::Update
                | page::Command::Enable
                | page::Command::Disable
        );
        let page = self.daemon.page();
        // before it is used: else it is gone after a restart
        if is_stored && !request.is_saved && !page.can_store(&full_id(id)) {
            return page::message(REFUSED, "the name of the alert is too long");
        }
        let json = request.payload;
        let (command, form) = match request.command {
            page::Command::Add | page::Command::Update => {
                let is_new = !request.is_saved;
                (Command::Change { json, is_new }, Form::Message)
            }
            page::Command::Remove => (Command::Remove, Form::Message),
            page::Command::Enable => (Command::Enable, Form::Message),
            page::Command::Disable => (Command::Disable, Form::Message),
            page::Command::Schema => (Command::Schema, Form::Json),
            page::Command::Get => (Command::Get, Form::Json),
            page::Command::ToFile => (Command::ToFile(json), Form::Yaml),
            page::Command::Test => {
                let (status, text) = self.try_out(id, json);
                return page::message(status, text);
            }
            page::Command::Restart => {
                return page::message(REFUSED, "alerts do not have this command");
            }
        };
        let (mut status, mut text) = self.answer(id, &command);
        if !(200..300).contains(&status) {
            return page::message(status, text);
        }
        if form == Form::Message {
            self.schedule.run_soon();
        }
        match request.command {
            page::Command::Add => {
                page.list(&full_id(id), request.source, page::Origin::Page, true);
                // it was switched off meanwhile, when the user wants that for this one or for all
                (status, text) = self.answer(id, &Command::State);
            }
            page::Command::Enable | page::Command::Disable => {
                page.show(&full_id(id), status != ACCEPTED_BUT_OFF);
            }
            _ => {}
        }
        page::Answer { status, form, text }
    }

    fn answer(&self, id: &str, command: &Command<'_>) -> Answer {
        let name = config::from_id(id);
        if matches!(command, Command::Change { is_new: true, .. }) {
            if self.daemon.is_taken(&name) == Some(true) {
                return (REFUSED, refusal(&name));
            }
            if name != id && config::to_id(&name) != id {
                // It would be a second entry for one alert.
                return (REFUSED, format!("write the name as {name}"));
            }
        }
        let answer = catch_unwind(AssertUnwindSafe(|| {
            lock(&self.config).answer(&name, command)
        }));
        answer.unwrap_or_else(|_| (REFUSED, "a defect ended the command".into()))
    }

    /// The nodes as they are now. None when the daemon ends.
    fn read_nodes(&self, time_ms: i64) -> Option<Nodes> {
        let nodes = self.daemon.nodes(time_ms)?;
        (!nodes.is_empty()).then(|| Nodes::new(nodes))
    }

    /// Runs the rules that are due. [`run`](Self::run) calls it each second.
    pub fn tick(&self) {
        if self.is_stopping() || self.awaits_replay() {
            return;
        }
        let now = self.daemon.clocks();
        let time_ms = ms_of(now.time_of_day);
        let are_all_disabled = self.daemon.are_all_disabled();
        match self
            .schedule
            .look(now, are_all_disabled, self.options.pause_after_sleep)
        {
            Look::Wait => return,
            Look::Go => {}
            Look::GoAgain => self.after_outage(time_ms),
        }
        if !self.schedule.is_due(time_ms) {
            return;
        }
        let start = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let nodes = self.read_nodes(time_ms);
            if let Some(nodes) = nodes.filter(|_| self.schedule.begin()) {
                self.schedule.end(self.evaluate_due(time_ms, &nodes));
            }
        }));
        self.counters.run(start.elapsed());
        if result.is_err() {
            self.end_after_defect(&mut lock(&self.state));
            if self.schedule.begin() {
                self.schedule.end(i64::MAX);
            }
        }
    }

    /// Evaluates the rules each second, until [`stop`](Self::stop). Then it stores everything. The thread of the rules.
    pub fn run(&self) {
        // until the collectors run and the nodes are back, missing data says nothing
        self.pause_now();
        while !self.is_stopping() {
            if self.daemon.must_wait() {
                thread::sleep(NOT_READY);
                continue;
            }
            self.wait(until_next_look(self.daemon.clocks().time_of_day));
            self.tick();
        }
        self.end();
    }

    /// Waits for the next look, and meanwhile starts the next script whenever one ends.
    fn wait(&self, how_long: Duration) {
        let until = Instant::now() + how_long;
        while !self.is_stopping() {
            let is_sending = self.send_more();
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let pause = if is_sending { left.min(SENDING) } else { left };
            let (mutex, wake) = &self.wake;
            let guard = lock(mutex);
            if !self.is_stopping() {
                drop(wake.wait_timeout(guard, pause));
            }
        }
    }

    /// Takes note of the scripts that ended, and starts those that waited for one of their places. Whether any is on its
    /// way. [`run`](Self::run) calls it between the runs.
    pub fn send_more(&self) -> bool {
        if self.is_stopping() {
            return false;
        }
        let is_sending = self.contain(|current| {
            let Some(state) = current else { return false };
            if !state.mails.is_any_on_way() {
                return false;
            }
            let time_ms = self.now_ms();
            if self.record_sent(state, time_ms) {
                self.send(state, time_ms);
            }
            state.mails.is_any_on_way()
        });
        is_sending.unwrap_or(false)
    }

    /// Takes note of the scripts that ended, also in the database. Whether there was any.
    fn record_sent(&self, state: &mut State, time_ms: i64) -> bool {
        let sent = state.mails.collect();
        if sent.is_empty() {
            return false;
        }
        self.counters.sent(&sent);
        let (mails, changed) = (state.mails.all(), state.mails.changed());
        if state
            .store
            .save_sent(time_ms, mails, changed, sent, tell_problem)
        {
            state.mails.set_stored();
        }
        true
    }

    fn send(&self, state: &mut State, time_ms: i64) {
        let script = Script {
            daemon: &self.daemon,
            raised: &state.raised,
            default_recipient: &self.options.default_recipient,
            is_summary_used: self.options.is_summary_used,
            time_limit: self.options.script_time_limit,
        };
        state.mails.send(time_ms, &script);
    }

    fn pause_now(&self) {
        let uptime = self.daemon.clocks().uptime;
        self.schedule.pause(uptime, self.options.pause_after_sleep);
    }

    /// Returns when the next rule is due, or the largest value when there is none.
    fn evaluate_due(&self, time_ms: i64, nodes: &Nodes) -> i64 {
        let next = self.contain(|current| {
            let state = current.as_mut()?;
            if self.awaits_database(state) {
                return Some(next_second_ms(time_ms));
            }
            self.run_state(state, time_ms, nodes)
        });
        next.flatten().unwrap_or(i64::MAX)
    }

    fn after_outage(&self, time_ms: i64) {
        self.contain(|current| {
            let Some(state) = current else { return };
            if state.unread_since.is_some() {
                state.was_away = true;
                return;
            }
            // Also the rules of the dashboard are to be told.
            self.take_in(state);
            state.engine.after_outage(time_ms);
        });
    }

    /// Stops the queries, then stores what there is. No run comes after it.
    fn end(&self) {
        self.stop_slow();
        {
            let (mutex, wake) = &self.wake;
            let _guard = lock(mutex);
            wake.notify_all();
        }
        self.contain(|current| {
            let time_ms = self.now_ms();
            let Some(mut state) = current.take() else {
                return;
            };
            // nothing was done, and nothing that was not read may be written over
            if state.unread_since.is_some() || state.loaded.is_some() {
                return;
            }
            let start = Instant::now();
            while state.mails.is_any_on_way() && start.elapsed() < LAST_MESSAGES {
                self.record_sent(&mut state, time_ms);
                thread::sleep(Duration::from_millis(20));
            }
            self.shelf.clear();
            self.database.end_readers();
            // Queries that were stopped look like queries that failed: the next daemon goes on from the run before.
            let has_rules = state.engine.next_run_ms(time_ms).is_some();
            if state.is_interrupted {
                self.record_sent(&mut state, time_ms);
            } else if state.store.is_open() || state.store.has_old_files() || has_rules {
                state.save(time_ms, &mut News::default(), true);
            }
            state.mails.stop();
        });
    }

    /// Takes what the user changed on the dashboard.
    fn take_changes(&self, state: &mut State) {
        state.changes = lock(&self.config).changes();
        state.files.set_dashboard(state.changes.rules.take());
    }

    /// Tells the dynamic configuration again of alerts that a person set back to their file. Whether that is done for all.
    fn list_again(&self) -> bool {
        let unlisted = lock(&self.config).unlisted();
        let mut is_done = true;
        for one in &unlisted {
            let id = full_id(&config::to_id(&one.name));
            if self.daemon.page().is_listed(&id) {
                is_done = false;
                continue;
            }
            self.list(one);
            lock(&self.config).set_listed(&one.name);
        }
        is_done
    }

    /// The names of rules that alerts of `health.d` have too.
    fn taken(&self, state: &State) -> BTreeSet<String> {
        let names: BTreeSet<_> = state.files.alerts().map(|(name, _)| name).collect();
        let is_taken = |name: &&str| {
            let known = self.daemon.is_taken(name);
            known.unwrap_or_else(|| state.refused.contains(*name))
        };
        names
            .into_iter()
            .filter(is_taken)
            .map(str::to_owned)
            .collect()
    }

    /// For the threads that show alerts.
    fn publish(&self, state: &mut State) {
        state.published = Arc::new(Published::new(
            &state.files,
            &state.engine,
            &state.refused,
            &state.shown,
            &self.options.default_recipient,
            state.errors_of_rules(),
            &state.asked,
        ));
        self.shelf.publish(state.published.clone());
    }

    fn run_state(&self, state: &mut State, time_ms: i64, nodes: &Nodes) -> Option<i64> {
        let is_listed = self.list_again();
        self.take_in(state);
        let mut news = News {
            sent: state.mails.collect(),
            ..News::default()
        };
        self.counters.sent(&news.sent);
        // Before the rules, which the end of the daemon can stop.
        if !news.sent.is_empty() {
            state.save(time_ms, &mut news, false);
        }
        let next = state.engine.next_run_ms(time_ms);
        let is_due = next.is_some_and(|next| next <= time_ms);
        if is_due {
            news.transitions = self.evaluate(state, time_ms, nodes)?;
            for transition in changes(&news.transitions) {
                state.mails.add(transition);
            }
        }
        // Without a rule nothing is stored, but alerts that Cloud knows have to end.
        if next.is_none() && !state.mails.is_busy() && is_listed {
            if state.store.has_old_files() {
                state.save(time_ms, &mut news, false);
            }
            self.update_cloud(state, time_ms, nodes, Some(&news.transitions));
            let again = state
                .store
                .has_old_files()
                .then_some(time_ms + SAVE_AGAIN_MS);
            return state.cloud.next_ms(time_ms).into_iter().chain(again).min();
        }
        state.save(time_ms, &mut news, false);
        if is_due {
            // After the log, where the readers look for the transitions of these alerts.
            self.publish(state);
        }
        for transition in changes(&news.transitions) {
            tell(transition, nodes);
            self.counters.transition();
        }
        let transitions = (is_due || next.is_none()).then_some(&*news.transitions);
        if transitions.is_some() || state.cloud.is_busy() {
            self.update_cloud(state, time_ms, nodes, transitions);
        }
        state.tell_problems();
        if state.mails.is_busy() {
            state.raised = state.raised();
            self.send(state, time_ms);
        }
        // Messages on their way, and silenced ones, are looked at each second.
        let soon = (state.mails.is_busy() || !is_listed).then_some(next_second_ms(time_ms));
        soon.into_iter()
            .chain(state.cloud.next_ms(time_ms))
            .chain(state.engine.next_run_ms(time_ms))
            .min()
    }

    fn update_cloud(
        &self,
        state: &mut State,
        time_ms: i64,
        nodes: &Nodes,
        transitions: Option<&[Transition]>,
    ) {
        let Some(tables) = self.daemon.cloud() else {
            return;
        };
        state.cloud.update(
            tables,
            time_ms,
            nodes,
            &state.published,
            transitions,
            &state.store,
        );
    }

    /// Takes into use what changed since the last run, and at the first one what the dashboard gave back.
    fn take_in(&self, state: &mut State) {
        let is_changed = lock(&self.config).version() != state.changes.version;
        if is_changed {
            self.take_changes(state);
        }
        let taken = self.taken(state);
        if is_changed || state.loaded.is_some() || taken != state.refused {
            let loaded = state.loaded.take();
            let saved = loaded.unwrap_or_else(|| state.engine.save());
            state.start(taken, saved, tell_problem);
            self.publish(state);
        }
    }

    /// Runs the rules that are due. None when the daemon stops.
    fn evaluate(&self, state: &mut State, time_ms: i64, nodes: &Nodes) -> Option<Vec<Transition>> {
        let reads = |guid: &[u8]| nodes.runs(guid);
        // for a rule that panics halfway
        let before = state.engine.save();
        let uptime = self.uptime();
        for (rule, &(times, again)) in &state.panics {
            if times <= RETRIES && uptime >= again {
                state.defective.remove(rule);
            }
        }
        let (world, mut messages) = loop {
            let mut world = World::new(self, &reads, nodes).guard(&state.engine, &state.defective);
            world.run_ms = Some(time_ms);
            let run = catch_unwind(AssertUnwindSafe(|| state.engine.run(time_ms, &world)));
            let panic = match run {
                Ok(messages) => break (world, messages),
                Err(panic) => panic,
            };
            // Without a rule to leave out, all of them stop.
            let rule = world.last_rule();
            let Some(rule) = rule.filter(|rule| !state.defective.contains(rule)) else {
                resume_unwind(panic);
            };
            let (times, again) = state.panics.entry(rule.clone()).or_default();
            *times += 1;
            let pause = FIRST_RETRY_US * 5u64.pow((*times - 1).min(RETRIES));
            *again = uptime.saturating_add(pause);
            let next = if *times <= RETRIES {
                format!("is tried again in {} minutes", pause / FIRST_RETRY_US)
            } else {
                "does not run until the files are loaded again".into()
            };
            tell_problem(&format!(
                "the alert {}: a defect stopped it, and it {next}",
                rule.0
            ));
            state.defective.insert(rule);
            state.start(state.refused.clone(), before.clone(), tell_problem);
        };
        if self.is_stopping() {
            state.is_interrupted = true;
            return None;
        }
        if std::mem::take(&mut state.has_new_rules) {
            state.find_origins(&self.options.default_recipient);
        }
        state.find_places(time_ms, &world, &self.options.default_recipient);
        // its queries can be stopped too, and then the places are wrong
        if self.is_stopping() {
            state.is_interrupted = true;
            return None;
        }
        messages.extend(state.beginnings(time_ms, &messages));
        let mut transitions = Vec::new();
        for message in messages {
            // None for an alert that never ran here.
            if let Some(shown) = state.shown.get_mut(&message.alert) {
                let id = state.store.next_transition(message.time_ms);
                transitions.push(shown.change(id, message));
            }
        }
        let alive: HashSet<u32> = alerts(&state.engine).map(|(_, alert)| alert.id).collect();
        state.shown.retain(|number, _| alive.contains(number));
        state.note_slow(time_ms, &world);
        state.asked.retain(|number, _| alive.contains(number));
        Some(transitions)
    }

    /// What a change would have done, without the lock of the alerts: they go on meanwhile.
    fn try_out(&self, id: &str, json: &str) -> Answer {
        let answer = catch_unwind(AssertUnwindSafe(|| self.try_now(id, json)));
        answer.unwrap_or_else(|_| (REFUSED, "a defect ended the test".into()))
    }

    fn try_now(&self, id: &str, json: &str) -> Answer {
        let _one = match self.trying.try_lock() {
            Ok(one) => one,
            Err(TryLockError::Poisoned(one)) => one.into_inner(),
            Err(TryLockError::WouldBlock) => return (BUSY, "another test runs, try again".into()),
        };
        if self.is_stopping() {
            return (BUSY, String::new());
        }
        let trial: Result<Trial, String> = lock(&self.config).trial(&config::from_id(id), json);
        let trial = match trial {
            Ok(trial) => trial,
            Err(problem) => return (REFUSED, problem),
        };
        let time_ms = self.now_ms();
        let Some(nodes) = self.read_nodes(time_ms) else {
            return (BUSY, String::new());
        };
        let start = Instant::now();
        let spent = || match self.is_stopping() {
            true => 1.0,
            false => start.elapsed().as_secs_f64() / TRIAL_TIME.as_secs_f64(),
        };
        let reads = |guid: &[u8]| nodes.runs(guid);
        let mut world = World::new(self, &reads, &nodes);
        world.end = Some(start + 2 * TRIAL_TIME);
        (OK, trial.run(&world, time_ms, spent))
    }

    /// The rules and alerts as the last run left them, as `/api/v1/rules` and `/api/v1/alerts` show them.
    pub fn listing(&self) -> Snapshot {
        Snapshot(self.shelf.published())
    }

    /// The answer of `/api/v1/rules` or `/api/v1/alerts`: the HTTP status and the JSON. `node`: only the alerts of that
    /// GUID. `query`: the parameters as in the URL.
    pub fn respond(&self, endpoint: Endpoint, node: Option<&str>, query: &str) -> (u16, String) {
        let listing = self.listing();
        prometheus::write(match endpoint {
            Endpoint::Alerts => Ok(listing.alerts(node)),
            Endpoint::Rules => Filter::new(query).map(|filter| listing.rules(node, &filter)),
        })
    }

    /// The figures of the rules about themselves.
    pub fn figures(&self) -> Figures {
        self.counters.figures(&self.shelf.published())
    }
}

/// The rules and alerts of one moment. It keeps no lock.
pub struct Snapshot(Arc<Published>);

impl Snapshot {
    /// The data of `/api/v1/alerts`.
    pub fn alerts(&self, node: Option<&str>) -> Listing<'_> {
        prometheus::alerts(&self.0, node)
    }

    /// The data of `/api/v1/rules`.
    pub fn rules(&self, node: Option<&str>, filter: &Filter) -> Listing<'_> {
        prometheus::rules(&self.0, node, filter)
    }
}

impl<D: Daemon> OtherAlerts for Alerts<D> {
    fn transitions(
        &self,
        which: &Which,
        goes_on: &dyn Fn() -> bool,
        visit: &mut dyn FnMut(history::Transition<'_>),
    ) {
        log::transitions(&self.database, which, goes_on, visit);
    }

    fn definition(&self, id: [u8; 16]) -> Option<definition::Definition> {
        log::definition(&self.database, id)
    }

    fn alerts(&self, node: &[u8; 16], visit: &mut dyn FnMut(&list::Alert<'_>)) {
        self.shelf.alerts(node, visit);
    }

    fn sums(&self, node: &[u8; 16]) -> Sums {
        self.shelf.sums(node)
    }

    fn pause(&self) {
        self.pause_now();
    }

    fn stop(&self) {
        self.end();
    }
}

impl State {
    /// Takes the files into use, without the rules of these names.
    fn start(&mut self, refused: BTreeSet<String>, saved: Saved, tell: impl Fn(&str)) {
        for (name, path) in self.files.alerts() {
            if refused.contains(name) && !self.refused.contains(name) {
                let path = path.display();
                tell(&format!("{path}: {}", refusal(name)));
            }
        }
        let files = self.files.rules(&refused, &self.changes.off);
        let overrides = self.changes.overrides.clone();
        self.engine = Engine::new(files, overrides, DEFAULT_INTERVAL_MS, saved);
        self.refused = refused;
        self.has_new_rules = true;
    }

    /// What the rules say now about the alerts that were there before.
    fn find_origins(&mut self, default_recipient: &str) {
        for described in self.engine.described_alerts() {
            if let Some(shown) = self.shown.get_mut(&described.alert.id) {
                shown.origin = origin(
                    &self.files,
                    &mut self.store,
                    &self.engine,
                    &described,
                    &shown.place,
                    default_recipient,
                );
            }
        }
    }

    fn save(&mut self, time_ms: i64, news: &mut News, is_last: bool) {
        let state = Stored {
            engine: &self.engine,
            shown: &self.shown,
            mails: self.mails.all(),
            changed: self.mails.changed(),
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
    fn find_places<D: Daemon>(
        &mut self,
        time_ms: i64,
        world: &World<'_, D>,
        default_recipient: &str,
    ) {
        let mut used: HashSet<(&str, String, String)> = HashSet::new();
        for (rule, alert) in alerts(&self.engine) {
            if let Some(Shown { place, .. }) = self.shown.get(&alert.id) {
                used.insert((&rule.name, place.node.clone(), place.chart.clone()));
            }
        }
        let mut numbers = place::Numbers::default();
        for described in self.engine.described_alerts() {
            let Described { rule, alert, .. } = described;
            if self.shown.contains_key(&alert.id) {
                continue;
            }
            // A panic costs this alert only, which is then not shown and not told.
            let found = catch_unwind(AssertUnwindSafe(|| {
                let series = world.selected(&rule.query, time_ms);
                let is_used = |node: &str, chart: &str| {
                    used.contains(&(&*rule.name, node.to_owned(), chart.to_owned()))
                };
                let place = place::place(
                    rule,
                    &alert.labels,
                    &series,
                    world.nodes,
                    is_used,
                    &mut numbers,
                );
                let origin = origin(
                    &self.files,
                    &mut self.store,
                    &self.engine,
                    &described,
                    &place,
                    default_recipient,
                );
                (place, origin)
            }));
            let Ok((place, origin)) = found else {
                tell_problem(&format!(
                    "the alert {}: a defect stopped it from being shown",
                    rule.name
                ));
                continue;
            };
            used.insert((&rule.name, place.node.clone(), place.chart.clone()));
            self.shown.insert(alert.id, Shown::new(place, origin));
        }
    }

    /// The raised alerts, the newest first.
    fn raised(&self) -> Raised {
        let raised = alerts(&self.engine).filter_map(|(rule, alert)| {
            let shown = self.shown.get(&alert.id)?;
            let since_ms = shown.changed_ms.unwrap_or_default();
            (alert.told > Level::Clear).then_some((Reverse(since_ms), alert.id, rule, alert, shown))
        });
        let mut newest: Vec<_> = raised.collect();
        newest.sort_unstable_by_key(|one| (one.0, one.1));
        let mut raised = Raised::default();
        for (Reverse(since_ms), id, rule, alert, shown) in newest {
            raised.add(&shown.place.node, alert.told, id, &rule.name, since_ms);
        }
        raised
    }

    /// Tells each problem of a rule once, as long as it lasts.
    /// The readers of [`Engine::alerts`], in its order.
    fn readers(&self) -> impl Iterator<Item = slow::Reader> {
        let rules = self.engine.alerts();
        slow::readers(rules.map(|(rule, ..)| (rule.name.as_str(), rule.query.text.as_str())))
    }

    /// What is wrong with each rule, in the order of [`Engine::alerts`]. A run without a new answer says nothing about that.
    fn errors_of_rules(&self) -> Vec<Option<String>> {
        let errors = self.engine.alerts().zip(self.readers());
        errors
            .map(|((.., error), reader)| match error {
                Some(slow::NOT_NEW) => self.errors.get(&reader).cloned(),
                error => error.map(str::to_owned),
            })
            .collect()
    }

    /// Keeps what the runs without a new answer need, and notes when the values of this run were asked.
    fn note_slow<D: Daemon>(&mut self, time_ms: i64, world: &World<'_, D>) {
        let answered = world.answered.borrow();
        let readers: Vec<_> = self.readers().collect();
        for ((_, alerts, error), reader) in self.engine.alerts().zip(readers) {
            if let Some(&at_ms) = answered.get(&reader) {
                for alert in alerts.values() {
                    if alert.value_ms == Some(time_ms) {
                        self.asked.insert(alert.id, (time_ms, at_ms));
                    }
                }
            }
            match error {
                Some(slow::NOT_NEW) => {}
                Some(error) => _ = self.errors.insert(reader, error.to_owned()),
                None => _ = self.errors.remove(&reader),
            }
        }
    }

    fn tell_problems(&mut self) {
        let problems = self.engine.alerts().zip(self.errors_of_rules());
        let problem = |((rule, ..), error): ((&Rule, _, _), Option<String>)| {
            Some(format!("the alert {}: {}", rule.name, error?))
        };
        let problems: BTreeSet<_> = problems.filter_map(problem).collect();
        for problem in problems.difference(&self.problems) {
            tell_problem(problem);
        }
        self.problems = problems;
    }
}

fn ms_of(us: u64) -> i64 {
    (us / 1000).cast_signed()
}

fn origin(
    files: &Files,
    store: &mut Store,
    engine: &Engine,
    described: &Described<'_>,
    place: &Place,
    default_recipient: &str,
) -> Origin {
    let Described {
        file, rule, alert, ..
    } = described;
    let settings = engine.settings(rule, alert);
    let definition = Definition::new(
        &place.context,
        rule,
        &settings,
        described.every_ms,
        default_recipient,
    );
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

/// The line of the log of alerts for a change of level, with the fields that people search it by.
fn tell(transition: &Transition, nodes: &Nodes) {
    let Transition { place, message, .. } = transition;
    let label = |name| text_of(&message.labels, name);
    let annotation = |name| text_of(&message.annotations, name);
    let [old, new] = [message.from, message.to].map(|level| status_of(level).name());
    let is_rising = message.from < message.to;
    let priority = match message.to {
        Level::Critical => "critical",
        Level::Warning if is_rising => "warning",
        Level::Warning => "info",
        Level::Clear => "notice",
    };
    let labels = vec![("netdata_host_id".to_owned(), place.node.clone())];
    let node = match nodes.named(&labels) {
        crate::nodes::Named::Node(Node { name, .. }) => name,
        _ => &place.node,
    };
    let name = label("alertname");
    let direction = if is_rising { "raised" } else { "lowered" };
    let because = transition.because();
    let summary = annotation("summary");
    tracing::info!(
        source = "health",
        priority,
        msg_id = "9ce0cb58ab8b44df82c4bf1ad9ee22de",
        node = %node,
        instance = %place.chart_name,
        context = %place.context,
        alert_id = message.alert,
        alert_transition_id = %transition.uuid,
        alert = name,
        alert_class = label("class"),
        alert_component = label("component"),
        alert_type = label("type"),
        alert_recipient = message.notify.as_deref().unwrap_or_default(),
        alert_units = %message.unit,
        alert_summary = summary,
        alert_info = annotation("description"),
        alert_value = message.value.unwrap_or(f64::NAN),
        alert_value_old = transition.old_value.unwrap_or(f64::NAN),
        alert_status = new,
        alert_status_old = old,
        alert_duration = transition.duration_ms / 1000,
        "ALERT '{name}' of '{}' on node '{node}', {direction} from {old} to {new}{because}.\n{summary}",
        place.chart_name,
    );
}

fn alerts(engine: &Engine) -> impl Iterator<Item = (&Rule, &Alert)> {
    engine
        .alerts()
        .flat_map(|(rule, alerts, _)| alerts.values().map(move |alert| (rule, alert)))
}

/// The daemon stores 95 so that it reads 95.00000000000001, which is above 95 and looks bad in a message. It keeps about
/// 7 digits of a value, so 15 lose nothing.
fn without_noise(value: f64) -> f64 {
    format!("{value:.14e}").parse().unwrap_or(value)
}

/// The data of the daemon during one run.
struct World<'a, D: Daemon> {
    data: nd_promql::Data<'a, D::Catalogue, D::Pages>,
    alerts: &'a Alerts<D>,
    nodes: &'a Nodes,
    options: EngineOptions,
    /// When all queries have to be done.
    end: Option<Instant>,
    /// When the rules run. None for a trial, and for a query that runs apart.
    run_ms: Option<i64>,
    /// The answers of queries that ask only for labels, which alerts of one rule share.
    answers: RefCell<HashMap<String, Rc<Vec<Row>>>>,
    /// The series of the selectors of a query, indexed once: of the first for places, and of all with what is gone.
    selected: Indexes,
    watched: Indexes,
    /// The queries of the engine's rules by their addresses, with the rule of each.
    rules: HashMap<usize, (String, String)>,
    /// The queries of which a rule judges each answer once, those of `expr`, by their addresses.
    readers: HashMap<usize, slow::Reader>,
    /// When the answers that rules got of queries that run apart were asked.
    answered: RefCell<HashMap<slow::Reader, i64>>,
    /// How long this run has waited for queries that turned out to take long.
    waited: Cell<Duration>,
    /// How often the rules of these queries run.
    intervals: HashMap<usize, i64>,
    /// Those of rules that do not run.
    blocked: HashSet<usize>,
    /// The last query of a rule that the engine asked for: that rule is at work.
    last: Cell<usize>,
}

/// By the text of the query of a rule.
type Indexes = RefCell<HashMap<String, Rc<Series>>>;

impl<'a, D: Daemon> World<'a, D> {
    fn new(alerts: &'a Alerts<D>, reads: &'a dyn Fn(&[u8]) -> bool, nodes: &'a Nodes) -> Self {
        let daemon = &alerts.daemon;
        Self {
            data: nd_promql::Data::new(
                daemon.catalogue(),
                daemon.pages(),
                reads,
                alerts.options.promql.pin_window_pages,
            ),
            alerts,
            nodes,
            options: alerts.engine_options(),
            end: None,
            run_ms: None,
            answers: RefCell::default(),
            selected: RefCell::default(),
            watched: RefCell::default(),
            rules: HashMap::new(),
            readers: HashMap::new(),
            answered: RefCell::default(),
            waited: Cell::default(),
            intervals: HashMap::new(),
            blocked: HashSet::new(),
            last: Cell::new(0),
        }
    }

    /// Notes the rules of the engine, which is about to run, and leaves out the defective ones.
    fn guard(mut self, engine: &Engine, defective: &BTreeSet<(String, String)>) -> Self {
        let intervals = engine
            .groups()
            .iter()
            .flat_map(|group| group.rules.iter().map(|_| group.interval_ms));
        let names = engine.alerts();
        let readers = slow::readers(names.map(|(rule, ..)| (&*rule.name, &*rule.query.text)));
        for (((rule, ..), interval_ms), reader) in engine.alerts().zip(intervals).zip(readers) {
            let main = std::ptr::from_ref(&rule.query) as usize;
            self.readers.insert(main, reader);
            let every_ms = rule.every_ms.unwrap_or(interval_ms);
            let name = (rule.name.clone(), rule.query.text.clone());
            let is_blocked = defective.contains(&name);
            for query in [Some(&rule.query), rule.when.as_ref()]
                .into_iter()
                .flatten()
            {
                let address = std::ptr::from_ref(query) as usize;
                if is_blocked {
                    self.blocked.insert(address);
                }
                self.rules.insert(address, name.clone());
                self.intervals.insert(address, every_ms);
            }
        }
        self
    }

    /// The name and query of the rule that the engine worked on last.
    fn last_rule(&self) -> Option<(String, String)> {
        self.rules.get(&self.last.get()).cloned()
    }

    fn selected(&self, query: &Query, time_ms: i64) -> Rc<Series> {
        let series = |_: &str| {
            let first = query.selector_texts().into_iter().next();
            Series::new(
                first
                    .map(|one| self.series(&one, time_ms, Self::ask_now))
                    .into_iter()
                    .collect(),
            )
        };
        Self::indexed(&self.selected, query, series)
    }

    fn watched(&self, query: &Query, time_ms: i64) -> Rc<Series> {
        let series = |_: &str| {
            let selectors = query.selector_texts().into_iter();
            // when there is no answer, nothing counts as gone
            let parts = selectors.map(|one| {
                let text = format!("last_over_time({one}[{LOOK_BACK}])");
                self.series(&text, time_ms, Self::rows)
            });
            Series::new(parts.collect())
        };
        Self::indexed(&self.watched, query, series)
    }

    fn indexed(indexes: &Indexes, query: &Query, make: impl FnOnce(&str) -> Series) -> Rc<Series> {
        if let Some(series) = indexes.borrow().get(&query.text) {
            return series.clone();
        }
        let series = Rc::new(make(&query.text));
        indexes
            .borrow_mut()
            .insert(query.text.clone(), series.clone());
        series
    }

    /// Whom a selector finds. Nobody when that fails: the query of the rule then says why.
    fn series(
        &self,
        text: &str,
        time_ms: i64,
        ask: impl Fn(&Self, &Query, i64) -> Result<Vec<Row>, String>,
    ) -> Rc<Vec<Row>> {
        if let Some(rows) = self.answers.borrow().get(text) {
            return rows.clone();
        }
        let query = Query::new(text, self.options);
        let rows = query.and_then(|query| ask(self, &query, time_ms));
        let rows = Rc::new(rows.unwrap_or_default());
        self.answers.borrow_mut().insert(text.into(), rows.clone());
        rows
    }

    /// Without the rows of nodes that are gone or do not run since the query was asked.
    fn still_there(&self, mut rows: Vec<Row>) -> Vec<Row> {
        rows.retain(|row| match self.nodes.named(&row.labels) {
            Named::Node(node) => node.runs,
            Named::Gone => false,
            Named::Unclear | Named::Nobody => true,
        });
        rows
    }

    /// The place of an alert stays what it was at first, so this waits for the answer.
    fn ask_now(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        self.ask(query, time_ms, QUERY_TIME)
    }

    fn ask(&self, query: &Query, time_ms: i64, limit: Duration) -> Result<Vec<Row>, String> {
        let end = Instant::now() + limit;
        let control = Control {
            cancellation: self.alerts.stopping.clone(),
            deadline: Some(self.end.map_or(end, |all| end.min(all))),
        };
        // Before the engine has changed anything, so only this rule fails.
        let rows = catch_unwind(AssertUnwindSafe(|| {
            query.rows(&self.data, time_ms, &control)
        }))
        .unwrap_or_else(|_| Err("a defect ended the query".into()));
        self.alerts.counters.query(rows.is_ok());
        let mut rows = rows?;
        for row in &mut rows {
            row.value = without_noise(row.value);
        }
        Ok(rows)
    }
}

impl<D: Daemon> Data for World<'_, D> {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        let address = std::ptr::from_ref(query) as usize;
        if self.rules.contains_key(&address) {
            self.last.set(address);
            // an error leaves the alerts of the rule as they are
            if self.blocked.contains(&address) {
                return Err("a defect stopped this rule, see the log".into());
            }
        }
        let (Some(patience), Some(run_ms)) = (self.alerts.patience, self.run_ms) else {
            return self.ask_now(query, time_ms);
        };
        let (slow, offset_ms) = (&self.alerts.slow, run_ms - time_ms);
        let every_ms = self.intervals.get(&self.last.get()).copied();
        let every_ms = every_ms.unwrap_or(DEFAULT_INTERVAL_MS).max(1);
        if Duration::from_millis(every_ms.unsigned_abs()) > slow::OFTEN {
            return self.ask_now(query, time_ms);
        }
        let next_due = every_ms - run_ms.rem_euclid(every_ms);
        let next_due = Duration::from_millis(next_due.unsigned_abs());
        let reader = self.readers.get(&address);
        let taken = slow.take(&query.text, offset_ms, reader, run_ms, next_due, patience);
        match taken {
            Some(slow::Taken::Waiting) => return Err(slow::NO_ANSWER.into()),
            Some(slow::Taken::Old) => return Err(slow::NOT_NEW.into()),
            Some(slow::Taken::Answer(answer, at_ms)) => {
                if let Some(reader) = reader {
                    self.answered.borrow_mut().insert(reader.clone(), at_ms);
                }
                return answer.map(|rows| self.still_there(rows));
            }
            None => {}
        }
        // after a start, many queries may take long: they do not each cost the whole patience
        let limit = if self.waited.get() < patience {
            patience
        } else {
            patience / 10
        };
        let start = Instant::now();
        let answer = self.ask(query, time_ms, limit);
        if answer.is_err() && start.elapsed() >= limit {
            self.waited.set(self.waited.get() + start.elapsed());
            slow.add(&query.text, offset_ms);
            return Err(slow::NO_ANSWER.into());
        }
        answer
    }

    fn removed(&self, rule: &Rule, labels: &Labels, time_ms: i64) -> bool {
        let series = self.watched(&rule.query, time_ms);
        place::is_removed(rule, labels, &series, self.nodes, time_ms, |node, chart| {
            self.alerts.daemon.chart(node, chart)
        })
    }
}

/// The thread of the rules shares the value with those that answer requests, when the daemon can be shared. Compiling
/// this is the check.
#[cfg(test)]
#[allow(dead_code)]
fn can_be_shared_between_threads<D: Daemon + Send + Sync>() {
    fn shared<T: Send + Sync>() {}
    shared::<Alerts<D>>();
}
