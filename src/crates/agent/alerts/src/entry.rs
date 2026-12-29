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
    files::Files,
    log::{self, OtherAlerts, Sums, Which, status_of},
    mail::Mails,
    nodes::{Node, Nodes},
    page::{self, ACCEPTED_BUT_OFF, BUSY, Form, OK, REFUSED, ROOT},
    place::{self, LOOK_BACK, Place},
    post::{self, Raised, Script},
    prometheus::{self, Data as Listing, Endpoint, Filter},
    published::{Published, refusal},
    readers::Shelf,
    schedule::{Look, Schedule, next_second_ms, until_next_look},
    store::{News, State as Stored, Store},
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
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    rc::Rc,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The longest time of one query. All rules wait for it.
const QUERY_TIME: Duration = Duration::from_secs(30);
/// How long the end of the daemon waits for messages on their way. Those that need longer are sent again after the start.
const LAST_MESSAGES: Duration = Duration::from_secs(1);
/// How long the trial of a change may take, and twice that when its last query is slow.
const TRIAL_TIME: Duration = Duration::from_secs(5);
/// When there are no rules and the disk does not work: how long until the files are stored again.
const SAVE_AGAIN_MS: i64 = 10_000;
/// How long the thread waits while the daemon is not ready.
const NOT_READY: Duration = Duration::from_millis(15);

const DEFECT: &str = "a defect stopped the alert rules, until the files are loaded again";

/// The alerts of `alerts.d`. The daemon makes one, calls [`load`](Self::load), and has a thread call
/// [`run`](Self::run).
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
    /// One trial of a change at a time.
    trying: Mutex<()>,
    /// The daemon ends: queries are stopped.
    stopping: Cancellation,
    /// Wakes the thread.
    wake: (Mutex<()>, Condvar),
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
    /// The changes of the dashboard that are in use, without their rules, which are in `files`.
    changes: Changes,
    /// The alerts as the last run left them.
    published: Arc<Published>,
    cloud: Cloud,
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
        let database = database::Alerts::new(&options.cache_directory, options.sqlite.clone());
        Self {
            daemon,
            database: Arc::new(database),
            options,
            state: Mutex::default(),
            config: Mutex::new(Config::new()),
            shelf: Shelf::default(),
            schedule: Schedule::new(),
            trying: Mutex::default(),
            stopping: Cancellation::default(),
            wake: Default::default(),
            counters: Counters::default(),
        }
    }

    pub fn daemon(&self) -> &D {
        &self.daemon
    }

    fn is_stopping(&self) -> bool {
        self.stopping.flag().load(Ordering::Acquire)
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
        let is_done = self.contain(|current| {
            let options = self.engine_options();
            let (mut state, saved) = match current.take() {
                Some(state) => {
                    let saved = state.engine.save();
                    (state, saved)
                }
                None => self.restore(&tell),
            };
            state.store.retention_ms =
                i64::try_from(self.options.log_retention.as_millis()).unwrap_or(i64::MAX);
            state.store.has_files = false;
            let stock = self.options.stock_directory.as_deref();
            for problem in state
                .files
                .load(&self.options.user_directory, stock, options)
            {
                tell(&problem);
            }
            self.list_all(&state.files, options);
            self.take_changes(&mut state);
            let taken = self.taken(&state);
            state.refused.clear();
            state.start(taken, saved, tell);
            for problem in state.engine.override_problems() {
                tell(&problem);
            }
            self.publish(&mut state);
            *current = Some(state);
        });
        let mut problems = problems.into_inner();
        if is_done.is_none() {
            problems.push(DEFECT.into());
        }
        self.schedule.run_soon();
        problems
    }

    /// What an earlier daemon left.
    fn restore(&self, tell: &impl Fn(&str)) -> (State, Saved) {
        let mut store = Store::new(self.database.clone());
        let past = store.load(tell);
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
            changes: Changes::default(),
            published: Arc::default(),
            cloud: Cloud::default(),
        };
        // any of the first half of its numbers
        let (random, _) = Uuid::new_v4().as_u64_pair();
        let new = Saved::starting_at(FIRST_OF_ALERTS_D | (random >> 34) as u32);
        (state, past.saved.unwrap_or(new))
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
        if self.is_stopping() {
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
            let wait = until_next_look(self.daemon.clocks().time_of_day);
            let (mutex, wake) = &self.wake;
            let guard = lock(mutex);
            if !self.is_stopping() {
                drop(wake.wait_timeout(guard, wait));
            }
            self.tick();
        }
        self.end();
    }

    fn pause_now(&self) {
        let uptime = self.daemon.clocks().uptime;
        self.schedule.pause(uptime, self.options.pause_after_sleep);
    }

    /// Returns when the next rule is due, or the largest value when there is none.
    fn evaluate_due(&self, time_ms: i64, nodes: &Nodes) -> i64 {
        let next = self.contain(|current| {
            let state = current.as_mut()?;
            let next = self.run_state(state, time_ms, nodes);
            // Queries that were stopped look like queries that failed. The daemon ends, and the next one goes on from the
            // run before.
            if self.is_stopping() {
                *current = None;
            }
            next
        });
        next.flatten().unwrap_or(i64::MAX)
    }

    fn after_outage(&self, time_ms: i64) {
        self.contain(|state| {
            if let Some(state) = state {
                state.engine.after_outage(time_ms);
            }
        });
    }

    /// Stops the queries, then stores what there is. No run comes after it.
    fn end(&self) {
        self.stopping.cancel();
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
            let start = Instant::now();
            while state.mails.is_any_on_way() && start.elapsed() < LAST_MESSAGES {
                let mut news = News {
                    sent: state.mails.collect(),
                    ..News::default()
                };
                self.counters.sent(&news.sent);
                state.save(time_ms, &mut news, false);
                thread::sleep(Duration::from_millis(20));
            }
            self.shelf.clear();
            self.database.end_readers();
            let has_rules = state.engine.next_run_ms(time_ms).is_some();
            if state.store.is_open() || state.store.has_old_files() || has_rules {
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
        ));
        self.shelf.publish(state.published.clone());
    }

    fn run_state(&self, state: &mut State, time_ms: i64, nodes: &Nodes) -> Option<i64> {
        let is_listed = self.list_again();
        let is_changed = lock(&self.config).version() != state.changes.version;
        if is_changed {
            self.take_changes(state);
        }
        let taken = self.taken(state);
        if is_changed || taken != state.refused {
            let saved = state.engine.save();
            state.start(taken, saved, tell_problem);
            self.publish(state);
        }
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
            let script = Script {
                daemon: &self.daemon,
                raised: state.raised(),
                default_recipient: &self.options.default_recipient,
                is_summary_used: self.options.is_summary_used,
                time_limit: self.options.script_time_limit,
            };
            state.mails.send(time_ms, &script);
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

    /// Runs the rules that are due. None when the daemon stops.
    fn evaluate(&self, state: &mut State, time_ms: i64, nodes: &Nodes) -> Option<Vec<Transition>> {
        let reads = |guid: &[u8]| nodes.runs(guid);
        let world = World::new(self, &reads, nodes);
        let mut messages = state.engine.run(time_ms, &world);
        if self.is_stopping() {
            return None;
        }
        if std::mem::take(&mut state.has_new_rules) {
            state.find_origins(&self.options.default_recipient);
        }
        state.find_places(time_ms, &world, &self.options.default_recipient);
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
                default_recipient,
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
    /// The answers of queries that ask only for labels, which alerts of one rule share.
    answers: RefCell<HashMap<String, Rc<Vec<Row>>>>,
}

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
            answers: RefCell::default(),
        }
    }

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

impl<D: Daemon> Data for World<'_, D> {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        let end = Instant::now() + QUERY_TIME;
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

    fn removed(&self, rule: &Rule, labels: &Labels, time_ms: i64) -> bool {
        let selectors = rule.query.selector_texts().into_iter();
        let rows: Vec<Row> = selectors
            .flat_map(|text| {
                let text = format!("last_over_time({text}[{LOOK_BACK}])");
                self.series(&text, time_ms).to_vec()
            })
            .collect();
        place::is_removed(rule, labels, &rows, self.nodes, time_ms, |node, chart| {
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
