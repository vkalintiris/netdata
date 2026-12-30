// SPDX-License-Identifier: GPL-3.0-or-later
// From netdata-alerts/src/entry.rs at 5e09cda807. Changed: one value in place of the statics, the daemon behind
// [`Daemon`], no lifetimes of C.
//! The rules as one value, their runs and their thread. `load` reads the files and the database, `state` is what a run
//! changes, `world` answers the engine while it runs, and `dashboard` serves the dynamic configuration.
use crate::{
    Daemon, Figures, Options,
    config::Config,
    database,
    definition::text_of,
    figures::Counters,
    log::{self, OtherAlerts, Sums, Which, status_of},
    nodes::{Node, Nodes},
    post::{self, Script},
    prometheus::{self, Data as Listing, Endpoint, Filter},
    published::Published,
    readers::Shelf,
    schedule::{Look, Schedule, next_second_ms, until_next_look},
    slow,
    store::News,
    transition::Transition,
};
use netdata_alert_rules::{engine::Message, query::Query, settings::Level};
use netdata_health_engine::answers::{definition, history, list};
use netdata_promql_engine::{EngineOptions, storage::Cancellation};
use std::{
    collections::{BTreeSet, HashSet},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

mod dashboard;
mod load;
mod state;
mod world;

use self::{
    state::{State, alerts},
    world::{QUERY_TIME, World},
};

/// How long the end of the daemon waits for messages on their way. Those that need longer are sent again after the start.
const LAST_MESSAGES: Duration = Duration::from_secs(1);
/// When there are no rules and the disk does not work: how long until the files are stored again.
const SAVE_AGAIN_MS: i64 = 10_000;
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

    /// Runs the engine. A rule that panics is left out, for a while or until the next load, and the run is made again.
    fn run_engine<'a>(
        &'a self,
        state: &mut State,
        time_ms: i64,
        reads: &'a dyn Fn(&[u8]) -> bool,
        nodes: &'a Nodes,
    ) -> (World<'a, D>, Vec<Message>) {
        // for a rule that panics halfway
        let before = state.engine.save();
        let uptime = self.uptime();
        for (rule, &(times, again)) in &state.panics {
            if times <= RETRIES && uptime >= again {
                state.defective.remove(rule);
            }
        }
        loop {
            let mut world = World::new(self, reads, nodes).guard(&state.engine, &state.defective);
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
        }
    }

    /// Runs the rules that are due. None when the daemon stops.
    fn evaluate(&self, state: &mut State, time_ms: i64, nodes: &Nodes) -> Option<Vec<Transition>> {
        let reads = |guid: &[u8]| nodes.runs(guid);
        let (world, mut messages) = self.run_engine(state, time_ms, &reads, nodes);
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

fn ms_of(us: u64) -> i64 {
    (us / 1000).cast_signed()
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

/// The thread of the rules shares the value with those that answer requests, when the daemon can be shared. Compiling
/// this is the check.
#[cfg(test)]
#[allow(dead_code)]
fn can_be_shared_between_threads<D: Daemon + Send + Sync>() {
    fn shared<T: Send + Sync>() {}
    shared::<Alerts<D>>();
}
