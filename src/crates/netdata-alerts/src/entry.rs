// SPDX-License-Identifier: GPL-3.0-or-later
//! The one engine of the Agent, and what the Agent gives it.
use crate::{
    cloud::Cloud,
    config::{self, Answer, Changes, Command, DEFAULT_INTERVAL_MS, Listed},
    db::set_directory,
    definition::{Definition, text_of},
    files::Files,
    interface as c,
    log::status_of,
    mail::Mails,
    nodes::{Node, Nodes},
    place::{self, Chart, LOOK_BACK, Place},
    post::{Raised, Script},
    published::{Published, refusal},
    readers,
    schedule::{Clocks, Look, Schedule},
    store::{News, State, Store, end_readers},
    transition::{Origin, Shown, Transition},
};
use netdata_agent::Agent;
use netdata_alert_rules::{
    engine::{Alert, Data, Described, Engine, Message, Saved},
    file::Rule,
    query::{Labels, Query, Row},
    settings::Level,
};
use netdata_health::{
    clocks, configuration, each_node,
    page::{self, ACCEPTED_BUT_OFF, Author, BUSY, Form, Kind, OK, REFUSED},
    silencers, told,
};
use netdata_health_engine::log::FIRST_OF_ALERTS_D;
use netdata_promql::Settings;
use netdata_promql_engine::{EngineOptions, storage::Control};
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeSet, HashMap, HashSet},
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::Path,
    rc::Rc,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The longest time of one query. All rules wait for it.
const QUERY_TIME: Duration = Duration::from_secs(30);
/// How long the end of the Agent waits for messages on their way. Those that need longer are sent again after the start.
const LAST_MESSAGES: Duration = Duration::from_secs(1);
/// How long the trial of a change may take, and twice that when its last query is slow. Meanwhile, other requests on the same
/// thread of the web server wait.
const TRIAL_TIME: Duration = Duration::from_secs(5);
/// When there are no rules and the disk does not work: how long until the files are stored again.
const SAVE_AGAIN_MS: i64 = 10_000;

static ALERTS: Mutex<Option<Alerts>> = Mutex::new(None);

static SCHEDULE: Schedule = Schedule::new();

/// They do not change while the Agent runs.
static SETTINGS: OnceLock<Settings> = OnceLock::new();

struct Alerts {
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
    /// The changes of the dashboard that are in use, without their rules, which are in `files`.
    changes: Changes,
    /// The alerts as the last run left them.
    published: Arc<Published>,
    cloud: Cloud,
}

fn lock() -> MutexGuard<'static, Option<Alerts>> {
    ALERTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Something in the rules is wrong.
fn tell_problem(text: &str) {
    #[cfg(feature = "agent-tests")]
    // SAFETY: the text is valid for the call.
    unsafe {
        c::nd_alerts_trace_problem(netdata_health::Bytes::of(text.as_bytes()));
    }
    told::error_of_rules(text);
}

const DEFECT: &str = "a defect stopped the alert rules, until the files are loaded again";

/// Runs `operation`, whose panic must not unwind into C. After one the alerts can be wrong, so the rules stop. When the files are
/// loaded again, they go on from what is in the database.
fn contain<T>(operation: impl FnOnce(&mut Option<Alerts>) -> T) -> Option<T> {
    let mut alerts = lock();
    let result = catch_unwind(AssertUnwindSafe(|| operation(&mut alerts)));
    if result.is_err() {
        end_after_defect(&mut alerts);
    }
    result.ok()
}

fn end_after_defect(alerts: &mut Option<Alerts>) {
    *alerts = None;
    readers::clear();
    tell_problem(DEFECT);
}

fn settings() -> Settings {
    *SETTINGS.get().expect("the files were loaded")
}

/// Now, in milliseconds.
fn now_ms() -> i64 {
    ms_of(clocks().0)
}

fn ms_of(us: u64) -> i64 {
    (us / 1000).cast_signed()
}

/// Returns what is wrong, which is told already.
///
/// # Safety
/// The texts must be valid.
pub(crate) unsafe fn load(options: &c::Options, settings: Settings) -> Vec<String> {
    // SAFETY: the caller promises it.
    let (user, stock) = unsafe { (c::string(options.user), c::string(options.stock)) };
    let health = netdata_health::settings::get();
    let default_recipient = String::from_utf8_lossy(netdata_health::settings::recipient());
    SETTINGS.get_or_init(|| settings);
    // SAFETY: as above.
    set_directory(unsafe { options.cache.get() });
    let problems = RefCell::default();
    let tell = |text: &str| {
        tell_problem(text);
        Vec::push(&mut problems.borrow_mut(), text.to_owned());
    };
    let is_done = contain(|current| {
        let engine_options = EngineOptions::from(settings);
        let (mut alerts, saved) = match current.take() {
            Some(alerts) => {
                let saved = alerts.engine.save();
                (alerts, saved)
            }
            None => {
                let mut store = Store::default();
                let past = store.load(tell);
                let alerts = Alerts {
                    files: Files::restore(past.files, engine_options),
                    engine: Engine::new(
                        Vec::new(),
                        Vec::new(),
                        DEFAULT_INTERVAL_MS,
                        Saved::default(),
                    ),
                    store,
                    mails: Mails::new(past.mails),
                    refused: BTreeSet::new(),
                    default_recipient: String::new(),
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
                (alerts, past.saved.unwrap_or(new))
            }
        };
        alerts.store.retention_ms = i64::from(health.log_retention) * 1000;
        alerts.default_recipient = default_recipient.into();
        alerts.store.has_files = false;
        let stock = health.is_stock_used.then(|| Path::new(&stock));
        for problem in alerts.files.load(Path::new(&user), stock, engine_options) {
            tell(&problem);
        }
        list_all(&alerts.files, engine_options);
        alerts.take_changes();
        let taken = alerts.taken();
        alerts.refused.clear();
        alerts.start(taken, saved, tell);
        for problem in alerts.engine.override_problems() {
            tell(&problem);
        }
        alerts.publish();
        *current = Some(alerts);
    });
    let mut problems = problems.into_inner();
    if is_done.is_none() {
        problems.push(DEFECT.into());
    }
    SCHEDULE.run_soon();
    problems
}

/// Tells the dynamic configuration of the alerts in the files. It calls back with what the user changed, now and in an earlier
/// Agent, and `configure` takes that.
fn list_all(files: &Files, options: EngineOptions) {
    let gone = config::lock().set_files(files, options);
    for name in gone {
        page::unlist(Kind::AlertsD, config::to_id(&name).as_bytes());
    }
    page::list_place(Kind::AlertsD);
    let listed = config::lock().listed();
    for one in &listed {
        list(one);
    }
}

fn list(one: &Listed) {
    let id = config::to_id(&one.name);
    list_as(id.as_bytes(), one.source.as_bytes(), one.author);
}

fn list_as(id: &[u8], source: &[u8], author: Author) {
    // also one that is off: the dynamic configuration would take that for the user's wish at the next start
    page::list(Kind::AlertsD, id, source, author, true);
}

/// Never waits for a run.
pub(crate) fn configure(request: &page::Request<'_>) -> page::Answer {
    // the last part of the id in the dynamic configuration
    let id = match request.alert {
        [] => request.added,
        id => id,
    };
    let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
    let (name, json) = (text(id), text(request.payload));
    let (command, form) = match request.command {
        page::Command::Add | page::Command::Update => {
            let is_new = !request.is_saved;
            (
                Command::Change {
                    json: &json,
                    is_new,
                },
                Form::Message,
            )
        }
        page::Command::Remove => (Command::Remove, Form::Message),
        page::Command::Enable => (Command::Enable, Form::Message),
        page::Command::Disable => (Command::Disable, Form::Message),
        page::Command::Schema => (Command::Schema, Form::Json),
        page::Command::Get => (Command::Get, Form::Json),
        page::Command::ToFile => (Command::ToFile(&json), Form::Yaml),
        page::Command::Test => {
            // SAFETY: the caller of the page follows the rules of `netdata_alerts_tick` for this command.
            let (status, text) = unsafe { try_out(&name, &json) };
            return page::Answer::message(status, text);
        }
        page::Command::Restart => {
            return page::Answer::message(REFUSED, "alerts do not have this command");
        }
    };
    let (mut status, mut text) = answer(&name, &command);
    if !(200..300).contains(&status) {
        return page::Answer::message(status, text);
    }
    if form == Form::Message {
        SCHEDULE.run_soon();
    }
    match request.command {
        page::Command::Add => {
            list_as(id, request.source, Author::Dashboard);
            // it was switched off meanwhile, when the user wants that for this one or for all
            (status, text) = answer(&name, &Command::State);
        }
        page::Command::Enable | page::Command::Disable => {
            page::show(Kind::AlertsD, id, status != ACCEPTED_BUT_OFF);
        }
        _ => {}
    }
    let text = text.into();
    page::Answer { status, form, text }
}

fn answer(id: &str, command: &Command<'_>) -> Answer {
    let name = config::from_id(id);
    if matches!(command, Command::Change { is_new: true, .. }) {
        if configuration::is_taken(name.as_bytes()) == Some(true) {
            return (REFUSED, refusal(&name));
        }
        if name != id && config::to_id(&name) != id {
            // It would be a second entry for one alert.
            return (REFUSED, format!("write the name as {name}"));
        }
    }
    let answer = catch_unwind(AssertUnwindSafe(|| config::lock().answer(&name, command)));
    answer.unwrap_or_else(|_| (REFUSED, "a defect ended the command".into()))
}

/// Runs `work` as a query of the Agent, which can be stopped. `None` when the Agent ends already. `is_run`: see `nd_alerts_query`.
/// A panic of `work` goes on here, past the C function in between.
fn query<T, W: FnOnce(&'static AtomicBool) -> T>(is_run: bool, work: W) -> Option<T> {
    unsafe extern "C" fn call<T, W: FnOnce(&'static AtomicBool) -> T>(
        context: *mut c_void,
        stop: *const bool,
    ) {
        // SAFETY: the flag is valid for the call, and changes only atomically. No value of the work outlives the call: what gets it
        // only borrows it, and MUST NOT keep a clone of the control.
        let stop: &'static AtomicBool = unsafe { AtomicBool::from_ptr(stop.cast_mut()) };
        // SAFETY: the context is `job` below, which nothing else uses during the call.
        let (work, result) =
            unsafe { &mut *context.cast::<(Option<W>, Option<thread::Result<T>>)>() };
        *result = work
            .take()
            .map(|work| catch_unwind(AssertUnwindSafe(|| work(stop))));
    }
    let mut job: (_, Option<thread::Result<T>>) = (Some(work), None);
    // SAFETY: the function gets what it expects.
    unsafe { c::nd_alerts_query(is_run, call::<T, W>, (&raw mut job).cast()) };
    job.1
        .map(|result| result.unwrap_or_else(|panic| resume_unwind(panic)))
}

/// The nodes as they are now. `None` without the Agent's own: it ends.
fn read_nodes(time_ms: i64) -> Option<Nodes> {
    let mut nodes = Vec::new();
    let mut has_own = false;
    each_node(&mut |node| {
        let state = node.state();
        // SAFETY: the host is there during the call.
        let guid = unsafe { c::string(state.guid) };
        let has_health = node.is_on();
        let is_ready = state.is_loaded && node.postponed_until() <= time_ms / 1000;
        let read = Node {
            guid,
            name: String::from_utf8_lossy(&node.name()).into_owned(),
            has_health,
            runs: state.is_online && has_health && is_ready,
            online_since_ms: state.is_online.then_some(state.online_since * 1000),
            is_in_cloud: state.has_cloud_id && node.is_in_cloud(),
        };
        // the first one is the own
        nodes.insert(if state.is_own { 0 } else { nodes.len() }, read);
        has_own |= state.is_own;
    });
    has_own.then(|| Nodes::new(nodes))
}

/// Runs the rules that are due.
///
/// # Safety
/// The caller must follow the rules of `netdata_alerts_tick`.
pub(crate) unsafe fn tick() {
    let (time_of_day, uptime) = clocks();
    let now = Clocks {
        time_of_day,
        uptime,
    };
    let time_ms = ms_of(time_of_day);
    match SCHEDULE.look(now, silencers::are_all_disabled(), pause_after_sleep()) {
        Look::Wait => return,
        Look::Go => {}
        Look::GoAgain => after_outage(time_ms),
    }
    if !SCHEDULE.is_due(time_ms) {
        return;
    }
    let work = |stop| {
        let nodes = read_nodes(time_ms);
        if let Some(nodes) = nodes.filter(|_| SCHEDULE.begin()) {
            // SAFETY: the caller follows the rules of `run`.
            SCHEDULE.end(unsafe { run(time_ms, &nodes, stop) });
        }
    };
    if catch_unwind(AssertUnwindSafe(|| query(true, work))).is_err() {
        end_after_defect(&mut lock());
        if SCHEDULE.begin() {
            SCHEDULE.end(i64::MAX);
        }
    }
}

fn pause_after_sleep() -> i32 {
    netdata_health::settings::get().pause_after_sleep
}

pub(crate) fn pause() {
    SCHEDULE.pause(clocks().1, pause_after_sleep());
}

/// What a change would have done, without the lock of the alerts: they go on meanwhile.
///
/// # Safety
/// The caller must follow the rules of `netdata_alerts_tick`.
unsafe fn try_out(id: &str, json: &str) -> Answer {
    // SAFETY: the caller promises it.
    let work = |stop| unsafe { try_now(id, json, stop) };
    match catch_unwind(AssertUnwindSafe(|| query(false, work))) {
        Ok(answer) => answer.unwrap_or((BUSY, String::new())),
        Err(_) => (REFUSED, "a defect ended the test".into()),
    }
}

/// # Safety
/// The same.
unsafe fn try_now(id: &str, json: &str, stop: &'static AtomicBool) -> Answer {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = match ONE.try_lock() {
        Ok(one) => one,
        Err(TryLockError::Poisoned(one)) => one.into_inner(),
        Err(TryLockError::WouldBlock) => return (BUSY, "another test runs, try again".into()),
    };
    let trial = config::lock().trial(&config::from_id(id), json);
    let trial = match trial {
        Ok(trial) => trial,
        Err(problem) => return (REFUSED, problem),
    };
    let time_ms = now_ms();
    let Some(nodes) = read_nodes(time_ms) else {
        return (BUSY, String::new());
    };
    // SAFETY: the caller follows the rules of `netdata_alerts_tick`, which are those of `attach`.
    let agent = unsafe { Agent::attach() };
    let start = Instant::now();
    let spent = || match stop.load(Ordering::Relaxed) {
        true => 1.0,
        false => start.elapsed().as_secs_f64() / TRIAL_TIME.as_secs_f64(),
    };
    let reads = |guid: &[u8]| nodes.runs(guid);
    let mut world = World::new(agent, &reads, &nodes, stop);
    world.end = Some(start + 2 * TRIAL_TIME);
    (OK, trial.run(&world, time_ms, spent))
}

/// Returns when the next rule is due, or the largest value when there is none.
///
/// # Safety
/// The caller must follow the rules of `netdata_alerts_tick`.
unsafe fn run(time_ms: i64, nodes: &Nodes, stop: &'static AtomicBool) -> i64 {
    let next = contain(|current| {
        let alerts = current.as_mut()?;
        // SAFETY: the caller follows the rules of `netdata_alerts_tick`, which are those of `attach`.
        let agent = unsafe { Agent::attach() };
        let next = alerts.run(time_ms, nodes, agent, stop);
        // Queries that were stopped look like queries that failed. The Agent ends, and the next one goes on from the run before.
        if stop.load(Ordering::Relaxed) {
            *current = None;
        }
        next
    });
    next.flatten().unwrap_or(i64::MAX)
}

fn after_outage(time_ms: i64) {
    contain(|alerts| {
        if let Some(alerts) = alerts {
            alerts.engine.after_outage(time_ms);
        }
    });
}

pub(crate) fn stop() {
    contain(|current| {
        let time_ms = now_ms();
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
            thread::sleep(Duration::from_millis(20));
        }
        readers::clear();
        end_readers();
        let has_rules = alerts.engine.next_run_ms(time_ms).is_some();
        if alerts.store.is_open() || alerts.store.has_old_files() || has_rules {
            alerts.save(time_ms, &mut News::default(), true);
        }
        alerts.mails.stop();
    });
}

impl Alerts {
    /// Takes what the user changed on the dashboard.
    fn take_changes(&mut self) {
        self.changes = config::lock().changes();
        self.files.set_dashboard(self.changes.rules.take());
    }

    /// Tells the dynamic configuration again of alerts that a person set back to their file. Whether that is done for all.
    fn list_again() -> bool {
        let unlisted = config::lock().unlisted();
        let mut is_done = true;
        for one in &unlisted {
            let id = config::to_id(&one.name);
            if page::is_listed(Kind::AlertsD, id.as_bytes()) {
                is_done = false;
                continue;
            }
            list(one);
            config::lock().set_listed(&one.name);
        }
        is_done
    }

    /// The names of rules that alerts of `health.d` have too.
    fn taken(&self) -> BTreeSet<String> {
        let names: BTreeSet<_> = self.files.alerts().map(|(name, _)| name).collect();
        let is_taken = |name: &&str| {
            configuration::is_taken(name.as_bytes()).unwrap_or_else(|| self.refused.contains(*name))
        };
        names
            .into_iter()
            .filter(is_taken)
            .map(str::to_owned)
            .collect()
    }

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

    /// For the threads that show alerts.
    fn publish(&mut self) {
        self.published = Arc::new(Published::new(
            &self.files,
            &self.engine,
            &self.refused,
            &self.shown,
            &self.default_recipient,
        ));
        readers::publish(self.published.clone());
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
                    &self.default_recipient,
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
        let is_listed = Self::list_again();
        let is_changed = config::lock().version() != self.changes.version;
        if is_changed {
            self.take_changes();
        }
        let taken = self.taken();
        if is_changed || taken != self.refused {
            let saved = self.engine.save();
            self.start(taken, saved, tell_problem);
            self.publish();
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
        // Without a rule nothing is stored, but alerts that Cloud knows have to end.
        if next.is_none() && !self.mails.is_busy() && is_listed {
            if self.store.has_old_files() {
                self.save(time_ms, &mut news, false);
            }
            self.update_cloud(time_ms, nodes, Some(&news.transitions));
            let again = self
                .store
                .has_old_files()
                .then_some(time_ms + SAVE_AGAIN_MS);
            return self.cloud.next_ms(time_ms).into_iter().chain(again).min();
        }
        self.save(time_ms, &mut news, false);
        if is_due {
            // After the log, where the readers look for the transitions of these alerts.
            self.publish();
        }
        changes(&news.transitions).for_each(tell);
        let transitions = (is_due || next.is_none()).then_some(&*news.transitions);
        if transitions.is_some() || self.cloud.is_busy() {
            self.update_cloud(time_ms, nodes, transitions);
        }
        self.tell_problems();
        if self.mails.is_busy() {
            let raised = self.raised();
            let default_recipient = self.default_recipient.clone();
            let script = Script {
                raised,
                default_recipient,
            };
            self.mails.send(time_ms, &script);
        }
        // Messages on their way, and silenced ones, are looked at each second.
        let soon = (self.mails.is_busy() || !is_listed).then_some(time_ms + 1000);
        soon.into_iter()
            .chain(self.cloud.next_ms(time_ms))
            .chain(self.engine.next_run_ms(time_ms))
            .min()
    }

    fn update_cloud(&mut self, time_ms: i64, nodes: &Nodes, transitions: Option<&[Transition]>) {
        self.cloud
            .update(time_ms, nodes, &self.published, transitions, &self.store);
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
        let world = World::new(agent, &reads, nodes, stop);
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
                &self.default_recipient,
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

fn tell(transition: &Transition) {
    #[cfg(feature = "agent-tests")]
    // SAFETY: all texts live until the call returns.
    unsafe {
        let because = netdata_health::Bytes::of(transition.because().as_bytes());
        c::nd_alerts_trace_transition(&for_c(transition), because);
    }

    let Transition { place, message, .. } = transition;
    let label = |name| text_of(&message.labels, name).as_bytes();
    let annotation = |name| text_of(&message.annotations, name).as_bytes();
    let event = told::Event {
        node: place.node.as_bytes(),
        alert: message.alert,
        transition: transition.uuid.into_bytes(),
        name: label("alertname"),
        chart_name: place.chart_name.as_bytes(),
        context: place.context.as_bytes(),
        class: label("class"),
        component: label("component"),
        kind: label("type"),
        recipient: message.notify.as_deref().unwrap_or_default().as_bytes(),
        units: message.unit.as_bytes(),
        summary: annotation("summary"),
        info: annotation("description"),
        old_status: status_of(message.from),
        status: status_of(message.to),
        old_value: transition.old_value.unwrap_or(f64::NAN),
        value: message.value.unwrap_or(f64::NAN),
        duration: transition.duration_ms / 1000,
    };
    told::of_rule(&event, transition.because());
}

/// The texts in it are those of `transition`.
#[cfg(feature = "agent-tests")]
fn for_c(transition: &Transition) -> c::Transition {
    let text = |text: &str| netdata_health::Bytes::of(text.as_bytes());
    let Transition { place, message, .. } = transition;
    let level = |level| match level {
        Level::Clear => c::Level::Clear,
        Level::Warning => c::Level::Warning,
        Level::Critical => c::Level::Critical,
    };
    let label = |name| text(text_of(&message.labels, name));
    let annotation = |name| text(text_of(&message.annotations, name));
    c::Transition {
        about: c::About {
            name: label("alertname"),
            node: text(&place.node),
            context: text(&place.context),
            chart: text(&place.chart),
            chart_name: text(&place.chart_name),
            unit: text(&message.unit),
            summary: annotation("summary"),
            info: annotation("description"),
            recipient: text(message.notify.as_deref().unwrap_or_default()),
            class: label("class"),
            component: label("component"),
            r#type: label("type"),
        },
        uuid: transition.uuid.into_bytes(),
        alert: message.alert,
        number: transition.number,
        time_ms: message.time_ms,
        from: level(message.from),
        to: level(message.to),
        value: message.value.unwrap_or(f64::NAN),
        old_value: transition.old_value.unwrap_or(f64::NAN),
        duration_ms: transition.duration_ms,
    }
}

fn alerts(engine: &Engine) -> impl Iterator<Item = (&Rule, &Alert)> {
    engine
        .alerts()
        .flat_map(|(rule, alerts, _)| alerts.values().map(move |alert| (rule, alert)))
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
    /// When all queries have to be done.
    end: Option<Instant>,
    /// The answers of queries that ask only for labels, which alerts of one rule share.
    answers: RefCell<HashMap<String, Rc<Vec<Row>>>>,
}

impl<'a> World<'a> {
    fn new(
        agent: Agent,
        reads: &'a dyn Fn(&[u8]) -> bool,
        nodes: &'a Nodes,
        stop: &'static AtomicBool,
    ) -> Self {
        let settings = settings();
        Self {
            data: netdata_promql::Data::new(agent, reads, settings.pin_window_pages),
            nodes,
            stop,
            options: EngineOptions::from(settings),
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

impl Data for World<'_> {
    fn rows(&self, query: &Query, time_ms: i64) -> Result<Vec<Row>, String> {
        let end = Instant::now() + QUERY_TIME;
        let control = Control {
            cancellation: self.stop.into(),
            deadline: Some(self.end.map_or(end, |all| end.min(all))),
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
            let found = netdata_health::nodes::chart(node.as_bytes(), chart.as_bytes())?;
            Some(Chart {
                is_obsolete: found.is_obsolete,
                every_ms: i64::from(found.every) * 1000,
                last_ms: found.last * 1000,
            })
        })
    }
}
