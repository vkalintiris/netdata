// SPDX-License-Identifier: GPL-3.0-or-later
//! Threads, the clock, and the life of modules.

use std::{
    io,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use nd_base::Microseconds;

use crate::{Env, Options, Setup, Sink};

const SECOND: u64 = 1_000_000;

/// One moment of collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    /// The wall clock.
    pub now: Microseconds,
    /// A clock that never steps, for delays.
    pub uptime: Duration,
    /// Since the module ran last; zero the first time.
    pub elapsed: Duration,
    /// Seconds between samples of the module, and so of its charts.
    pub update_every: u32,
}

impl Tick {
    /// The clocks now.
    pub fn read(update_every: u32) -> Self {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            now: u64::try_from(wall.as_micros()).unwrap_or(u64::MAX),
            uptime: uptime(),
            elapsed: Duration::ZERO,
            update_every,
        }
    }
}

fn uptime() -> Duration {
    nix::time::clock_gettime(nix::time::ClockId::CLOCK_MONOTONIC).map_or(Duration::ZERO, Into::into)
}

/// What a module has while it collects.
#[derive(Clone, Copy)]
pub struct Cx<'a> {
    pub sink: &'a dyn Sink,
    pub tick: Tick,
}

/// Something that is done less often than the module runs. It is due the first time, and then in each interval of the wall
/// clock once, also when some were missed.
#[derive(Clone, Copy, Debug)]
pub struct Every {
    seconds: u64,
    last: Option<u64>,
}

impl Every {
    /// Zero is always due.
    pub fn new(seconds: u32) -> Self {
        Self {
            seconds: seconds.into(),
            last: None,
        }
    }
    pub fn due(&mut self, tick: &Tick) -> bool {
        if self.seconds == 0 {
            return true;
        }
        let interval = Some(tick.now / SECOND / self.seconds);
        std::mem::replace(&mut self.last, interval) != interval
    }
}

/// Why a module did not collect.
#[derive(Debug)]
pub enum Failure {
    /// Try again at the next tick, and after a failed start in a minute. Errors of files become this with `?`.
    Skip(String),
    /// The module does not run again until the program starts again.
    Disable(String),
    /// The whole program ends, as when a server went away and everything has to begin anew. Inside of the daemon it is
    /// [`Failure::Disable`].
    End(Ending),
}

/// Why a program ends by itself, which decides whether the daemon starts it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    /// It cannot work here: not before the daemon itself starts again.
    Disable(String),
    /// In ten intervals, when it had sent samples in this run. Otherwise it is disabled.
    Failed(String),
    /// Also without samples, but not for ever.
    Again(String),
}

impl Ending {
    /// For `map_err`, as the others here.
    pub fn disable(why: impl ToString) -> Self {
        Self::Disable(why.to_string())
    }
    pub fn failed(why: impl ToString) -> Self {
        Self::Failed(why.to_string())
    }
    pub fn again(why: impl ToString) -> Self {
        Self::Again(why.to_string())
    }
}

impl std::fmt::Display for Ending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disable(why) | Self::Failed(why) | Self::Again(why) => f.write_str(why),
        }
    }
}

impl Failure {
    /// For `map_err`.
    pub fn disable(error: impl ToString) -> Self {
        Self::Disable(error.to_string())
    }
    /// For `map_err`. The program ends as [`Ending::Failed`].
    pub fn end(error: impl ToString) -> Self {
        Self::End(Ending::failed(error))
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Skip(why) | Self::Disable(why) => f.write_str(why),
            Self::End(ending) => ending.fmt(f),
        }
    }
}
impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Skip(error.to_string())
    }
}

pub trait Module {
    /// Seconds between two calls. Less than the interval of the host counts as that.
    fn every(&self) -> u32 {
        0
    }
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure>;
}

/// How a module runs. The functions make it: they read all options and open the files it cannot do without. After
/// [`Failure::Skip`] they are called again each minute, since something may be missing only while the host starts; so they
/// start helpers last. [`Failure::Disable`] is for what will not come.
///
/// A module with rows for a Function also says how to take them away. That is done when it does not run again while the
/// program goes on: nothing would update them, and they would show their last values for good.
///
/// `X` is what the modules share, [`Setup::shared`].
pub enum Start<X = ()> {
    /// It is called at each tick.
    Module(StartModule<X>),
    /// It has a loop of its own.
    Loop(StartLoop<X>),
    /// [`Start::Module`], and what takes its rows away.
    ModuleWithRows(StartModule<X>, fn(&X)),
    /// [`Start::Loop`], and what takes its rows away.
    LoopWithRows(StartLoop<X>, fn(&X)),
}

// derived ones would ask the same of `X`
impl<X> Clone for Start<X> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<X> Copy for Start<X> {}

/// Makes a module that is called at each tick.
pub type StartModule<X = ()> = fn(&Env<X>) -> Result<Box<dyn Module>, Failure>;
/// Makes the loop of a module.
pub type StartLoop<X = ()> = fn(&Env<X>) -> Result<Body, Failure>;

impl<X> Start<X> {
    /// What makes the module, when it is called at ticks.
    pub fn module(self) -> Option<StartModule<X>> {
        match self {
            Self::Module(start) | Self::ModuleWithRows(start, _) => Some(start),
            Self::Loop(_) | Self::LoopWithRows(..) => None,
        }
    }

    /// What takes the rows of the module away, when it has some.
    pub fn on_end(self) -> Option<fn(&X)> {
        match self {
            Self::Module(_) | Self::Loop(_) => None,
            Self::ModuleWithRows(_, on_end) | Self::LoopWithRows(_, on_end) => Some(on_end),
        }
    }
}

/// The body of a thread.
pub type Body = Box<dyn FnOnce(&Worker) + Send>;

/// The entry of a module in the list that a program starts.
pub struct ModuleDef<X = ()> {
    /// Its name in the options, and in the logs.
    pub name: &'static str,
    /// Its name in the charts of the daemon about itself.
    pub job: &'static str,
    /// The plugin and the module that the charts show.
    pub plugin: &'static str,
    pub module: &'static str,
    /// The section and the name of an option above its own switch, when several modules share one.
    pub master_switch: Option<(&'static str, &'static str)>,
    /// The section of the option `name` that switches it.
    pub switch_section: &'static str,
    pub enabled: bool,
    /// The section with its options; empty is that of its switch, a colon and the name.
    pub own_section: &'static str,
    /// Seconds that one call of it may take, also its start. Zero is two minutes. When all modules of a program take longer,
    /// they hang: the program ends, and the daemon starts it again. Give more to a module that may really take so long.
    pub patience: u32,
    /// Modules with the same thread run one after the other, in the order of the list.
    pub thread: &'static str,
    pub start: Start<X>,
}

impl<X> Clone for ModuleDef<X> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<X> Copy for ModuleDef<X> {}

/// How long a call may take, unless [`ModuleDef::patience`] says it.
const PATIENCE: Duration = Duration::from_secs(120);

/// Seconds between two tries to start a module.
const RETRY_START: u64 = 60;

/// Why a module that panicked does not run any more.
const BUG: &str = "it has a bug";

/// The thread of the modules of a program that ask for no other.
const THREAD: &str = "COLLECT";

impl<X> ModuleDef<X> {
    /// A module of a program of its own, in the usual case: `plugin` is the program, as `perf.plugin`, and `name` is the
    /// module in the charts, in the logs and as the section of options. Change what differs with
    /// `ModuleDef { ..ModuleDef::new(...) }`.
    pub const fn new(plugin: &'static str, name: &'static str, start: Start<X>) -> Self {
        Self {
            name,
            job: name,
            plugin,
            module: name,
            master_switch: None,
            switch_section: "plugins",
            enabled: true,
            patience: 0,
            own_section: name,
            thread: THREAD,
            start,
        }
    }

    /// Whether the user left it on.
    pub fn is_on(&self, options: &dyn Options) -> bool {
        self.master_switch
            .is_none_or(|(section, name)| options.boolean(section, name, true))
            && options.boolean(self.switch_section, self.name, self.enabled)
    }

    fn patience(&self) -> Duration {
        match self.patience {
            0 => PATIENCE,
            seconds => Duration::from_secs(seconds.into()),
        }
    }

    pub(crate) fn section(&self) -> String {
        if self.own_section.is_empty() {
            format!("{}:{}", self.switch_section, self.name)
        } else {
            self.own_section.into()
        }
    }
}

/// Tells threads to end, and wakes those that wait.
pub struct Stop {
    set: AtomicBool,
    lock: Mutex<()>,
    changed: Condvar,
    /// The first end can be read when the second one is closed.
    signal: Option<(UnixStream, Mutex<Option<UnixStream>>)>,
}

impl Default for Stop {
    fn default() -> Self {
        let pair = UnixStream::pair();
        Self {
            set: AtomicBool::new(false),
            lock: Mutex::new(()),
            changed: Condvar::new(),
            signal: pair
                .ok()
                .map(|(here, there)| (here, Mutex::new(Some(there)))),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Stop {
    pub fn is_set(&self) -> bool {
        self.set.load(Relaxed)
    }
    pub fn set(&self) {
        let guard = lock(&self.lock);
        self.set.store(true, Relaxed);
        drop(guard);
        self.changed.notify_all();
        if let Some((_, there)) = &self.signal {
            lock(there).take();
        }
    }
    /// Sleeps. False when it must end now.
    pub fn sleep(&self, time: Duration) -> bool {
        let guard = lock(&self.lock);
        let waited = self
            .changed
            .wait_timeout_while(guard, time, |()| !self.is_set());
        drop(waited);
        !self.is_set()
    }
    /// Lets those in [`Stop::sleep_while`] look again.
    fn wake(&self) {
        drop(lock(&self.lock));
        self.changed.notify_all();
    }
    /// Sleeps while `condition` holds, for `time` at most, and not after the stop.
    fn sleep_while(&self, time: Duration, condition: impl Fn() -> bool) {
        let guard = lock(&self.lock);
        let sleep = |(): &mut ()| !self.is_set() && condition();
        drop(self.changed.wait_timeout_while(guard, time, sleep));
    }
    /// It becomes readable when the stop is set, for `poll`. None when the process had no file descriptors left.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.signal.as_ref().map(|(here, _)| here.as_fd())
    }
}

/// How often and how long a module worked, for the charts of a program about itself.
pub struct JobTime {
    pub thread: String,
    pub job: &'static str,
    module: &'static str,
    /// How long one run may take.
    patience: Duration,
    is_helper: bool,
    runs: AtomicU64,
    busy: AtomicU64,
    state: Mutex<State>,
}

/// What a job does now.
#[derive(Clone, Copy)]
enum State {
    /// It has to start: that was not tried yet, or it failed and is tried again.
    Waiting,
    Idle,
    Running {
        /// By [`uptime`].
        since: Duration,
        /// It is the start that runs.
        is_start: bool,
        /// The log says that it is stuck.
        is_reported: bool,
    },
    Ended,
}

/// The time of a job that is alive.
struct Job(Arc<JobTime>);

impl std::ops::Deref for Job {
    type Target = JobTime;
    fn deref(&self) -> &JobTime {
        &self.0
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.0.set(State::Ended);
    }
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}

impl JobTime {
    pub fn runs(&self) -> u64 {
        self.runs.load(Relaxed)
    }
    /// In total. It includes the run in progress, so a module that hangs shows.
    pub fn busy(&self) -> Duration {
        let done = Duration::from_micros(self.busy.load(Relaxed));
        done + self.running_for().unwrap_or_default()
    }
    fn state(&self) -> State {
        *lock(&self.state)
    }
    fn set(&self, state: State) -> State {
        std::mem::replace(&mut *lock(&self.state), state)
    }
    /// How long the run in progress takes already, also when it is the start.
    fn running_for(&self) -> Option<Duration> {
        match self.state() {
            State::Running { since, .. } => Some(uptime().saturating_sub(since)),
            _ => None,
        }
    }
    /// Its start succeeded once.
    fn has_started(&self) -> bool {
        match self.state() {
            State::Waiting => false,
            State::Idle => true,
            State::Running { is_start, .. } => !is_start,
            State::Ended => self.runs() > 0,
        }
    }
    /// Says in the log that it is stuck, once for each run.
    fn report(&self, limit: Duration) {
        if let State::Running { is_reported, .. } = &mut *lock(&self.state)
            && !std::mem::replace(is_reported, true)
        {
            tracing::error!(
                "the module {} is stuck: it takes longer than {} seconds",
                self.module,
                limit.as_secs()
            );
        }
    }
    /// Runs something that may get stuck, without counting it. `next` says what follows.
    fn observe<T>(
        &self,
        is_start: bool,
        work: impl FnOnce() -> T,
        next: impl FnOnce(&T) -> State,
    ) -> T {
        self.set(State::Running {
            since: uptime(),
            is_start,
            is_reported: false,
        });
        let result = work();
        if let State::Running {
            is_reported: true, ..
        } = self.set(next(&result))
        {
            tracing::info!("the module {} goes on", self.module);
        }
        result
    }
    fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = self.observe(false, work, |_| State::Idle);
        self.busy.fetch_add(micros(start.elapsed()), Relaxed);
        self.runs.fetch_add(1, Relaxed);
        result
    }
}

/// The threads of the collectors.
#[derive(Default)]
pub(crate) struct Threads {
    pub stop: Arc<Stop>,
    running: Mutex<Vec<(String, JoinHandle<()>)>>,
    jobs: Mutex<Vec<Arc<JobTime>>>,
    sink: Mutex<Option<Arc<dyn Sink>>>,
    /// The threads that have not ended.
    alive: Arc<AtomicUsize>,
    ending: OnceLock<Ending>,
    /// Why modules do not run any more, each with its name.
    disabled: Mutex<Vec<(&'static str, String)>>,
}

/// One of them. It ends also by a panic.
struct Alive {
    count: Arc<AtomicUsize>,
    stop: Arc<Stop>,
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Relaxed);
        self.stop.wake();
    }
}

impl Threads {
    pub fn new(stop: Arc<Stop>) -> Self {
        Self {
            stop,
            ..Self::default()
        }
    }

    /// The first reason counts.
    pub fn end(&self, ending: Ending) {
        let _ = self.ending.set(ending);
        self.stop.wake();
    }

    fn disabled(&self, module: &'static str, why: String) {
        lock(&self.disabled).push((module, why));
    }

    fn job<X>(&self, thread: &str, module: &ModuleDef<X>, is_helper: bool) -> Job {
        let time = Arc::new(JobTime {
            thread: thread.into(),
            job: module.job,
            module: module.name,
            patience: module.patience(),
            is_helper,
            runs: AtomicU64::new(0),
            busy: AtomicU64::new(0),
            state: Mutex::new(State::Waiting),
        });
        lock(&self.jobs).push(time.clone());
        Job(time)
    }

    /// `is_helper` when the module itself runs on another thread.
    pub fn spawn<X>(&self, name: &str, module: &ModuleDef<X>, is_helper: bool, body: Body) {
        let Some(sink) = lock(&self.sink).clone() else {
            tracing::error!(source = "collector", "{name} started before the collectors");
            return;
        };
        let time = self.job(name, module, is_helper);
        time.set(State::Idle);
        let worker = Worker {
            stop: self.stop.clone(),
            sink,
            time,
        };
        self.start(name, module.name, move || body(&worker));
    }

    fn start(&self, name: &str, module: &'static str, body: impl FnOnce() + Send + 'static) {
        self.alive.fetch_add(1, Relaxed);
        let alive = Alive {
            count: self.alive.clone(),
            stop: self.stop.clone(),
        };
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _alive = alive;
                let _span =
                    tracing::error_span!("collector", source = "collector", module).entered();
                if catch_unwind(AssertUnwindSafe(body)).is_err() {
                    tracing::error!("the thread of the collector ended by a bug");
                }
            });
        match thread {
            Ok(thread) => lock(&self.running).push((name.into(), thread)),
            Err(error) => {
                tracing::error!(
                    source = "collector",
                    "cannot start the thread {name}: {error}"
                );
            }
        }
    }
}

/// A thread with a loop of its own.
pub struct Worker {
    pub stop: Arc<Stop>,
    pub sink: Arc<dyn Sink>,
    time: Job,
}

impl Worker {
    /// Sleeps until the next tick of `clock`. None when the thread must end.
    pub fn next(&self, clock: &mut Clock) -> Option<Tick> {
        clock.wait(&self.stop)
    }
    /// Does the work and counts its time. Waiting does not belong into it.
    pub fn work<T>(&self, tick: Tick, work: impl FnOnce(&Cx<'_>) -> T) -> T {
        let cx = Cx {
            sink: &*self.sink,
            tick,
        };
        self.time.measure(|| {
            let result = work(&cx);
            self.sink.end_of_tick();
            result
        })
    }
}

/// Ticks at multiples of the interval on the wall clock, plus a part of a second that differs between threads, so that they
/// do not all wake at once. Ticks that were missed are skipped.
#[derive(Debug)]
pub struct Clock {
    update_every: u32,
    offset: Microseconds,
    last: Option<Duration>,
}

impl Clock {
    pub fn new(update_every: u32) -> Self {
        use std::hash::{BuildHasher, RandomState};
        let random = RandomState::new().hash_one(update_every);
        Self {
            update_every: update_every.max(1),
            // the range of the C daemon: late enough for the kernel to have finished the second
            offset: 150_000 + random % 350_000,
            last: None,
        }
    }

    fn until_next(&self, now: Microseconds) -> Duration {
        let step = u64::from(self.update_every) * SECOND;
        Duration::from_micros(step - now % step + self.offset)
    }

    fn wait(&mut self, stop: &Stop) -> Option<Tick> {
        let pause = self.until_next(Tick::read(self.update_every).now);
        if !stop.sleep(pause) {
            return None;
        }
        let tick = Tick::read(self.update_every);
        let last = self.last.replace(tick.uptime);
        Some(Tick {
            elapsed: last.map_or(Duration::ZERO, |last| tick.uptime.saturating_sub(last)),
            ..tick
        })
    }
}

/// A module that was started.
struct Slot<X> {
    module: Box<dyn Module>,
    name: &'static str,
    on_end: Option<fn(&X)>,
    every: Every,
    update_every: u32,
    last: Option<Duration>,
    time: Job,
    failing: bool,
}

impl<X> Slot<X> {
    /// False when it must not run again.
    fn run(&mut self, threads: &Threads, sink: &dyn Sink, tick: Tick) -> bool {
        if !self.every.due(&tick) {
            return true;
        }
        let last = self.last.replace(tick.uptime);
        let cx = Cx {
            sink,
            tick: Tick {
                elapsed: last.map_or(Duration::ZERO, |last| tick.uptime.saturating_sub(last)),
                update_every: self.update_every,
                ..tick
            },
        };
        let _span =
            tracing::error_span!("collector", source = "collector", module = self.name).entered();
        let module = &mut self.module;
        let result = self
            .time
            .measure(|| catch_unwind(AssertUnwindSafe(|| module.collect(&cx))));
        match result {
            Ok(Ok(())) => self.failing = false,
            Ok(Err(Failure::Skip(why))) => {
                if !std::mem::replace(&mut self.failing, true) {
                    tracing::error!("{why}; it is tried again until it works");
                }
            }
            Ok(Err(Failure::Disable(why))) => {
                tracing::info!("disabled: {why}");
                threads.disabled(self.name, why);
                return false;
            }
            Ok(Err(Failure::End(ending))) => {
                tracing::info!("ended: {ending}");
                threads.end(ending);
                return false;
            }
            Err(_) => {
                tracing::error!("disabled, because it has a bug");
                threads.disabled(self.name, BUG.into());
                return false;
            }
        }
        true
    }
}

/// What [`Running::look_for_stuck`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Look {
    /// Some module works. Before this time no other can count as stuck.
    Again(Duration),
    /// Nothing is collected any more, because of these.
    AllStuck(String),
}

/// Collectors at work.
pub struct Running<X = ()> {
    setup: Arc<Setup<X>>,
    /// The least patience of the modules: none can get stuck sooner.
    patience: Duration,
}

/// Starts the modules that the user did not switch off.
pub fn start<X: Send + Sync + 'static>(
    modules: &[ModuleDef<X>],
    setup: &Arc<Setup<X>>,
    sink: Arc<dyn Sink>,
) -> Running<X> {
    *lock(&setup.threads.sink) = Some(sink.clone());
    let mut threads: Vec<(&'static str, Vec<ModuleDef<X>>)> = Vec::new();
    for module in modules {
        if !module.is_on(&*setup.options) {
            continue;
        }
        match threads.iter_mut().find(|(name, _)| *name == module.thread) {
            Some((_, modules)) => modules.push(*module),
            None => threads.push((module.thread, vec![*module])),
        }
    }
    for (name, modules) in threads {
        let (setup_, sink) = (setup.clone(), sink.clone());
        setup
            .threads
            .start(name, "", move || run(name, &modules, &setup_, &sink));
    }
    let patience = modules.iter().map(ModuleDef::patience).min();
    Running {
        setup: setup.clone(),
        patience: patience.unwrap_or(PATIENCE),
    }
}

/// A module that has to start.
struct Waiting<X> {
    def: ModuleDef<X>,
    time: Job,
    tried_at: Option<Duration>,
}

/// What became of the start of a module.
enum Started<X> {
    Runs(Slot<X>),
    /// To be tried again.
    Waits(Waiting<X>),
    /// It has a thread of its own, or does not run.
    Left,
}

impl<X: Send + Sync + 'static> Waiting<X> {
    fn is_due(&self, now: Duration) -> bool {
        let since = self.tried_at.map(|at| now.saturating_sub(at));
        since.is_none_or(|since| since.as_secs() >= RETRY_START)
    }

    fn start(mut self, thread: &str, setup: &Arc<Setup<X>>, now: Duration) -> Started<X> {
        let def = self.def;
        let env = setup.env(&def);
        let _span =
            tracing::error_span!("collector", source = "collector", module = def.name).entered();
        let start = || match def.start {
            Start::Module(start) | Start::ModuleWithRows(start, _) => start(&env).map(Some),
            Start::Loop(start) | Start::LoopWithRows(start, _) => {
                let body = start(&env)?;
                start_loop(thread, &def, setup, body);
                Ok(None)
            }
        };
        let started = self.time.observe(
            true,
            || catch_unwind(AssertUnwindSafe(start)),
            |result| match result {
                Ok(Ok(Some(_))) => State::Idle,
                _ => State::Waiting,
            },
        );
        let first = self.tried_at.replace(now).is_none();
        match started {
            Ok(Ok(Some(module))) => {
                let update_every = module.every().max(setup.update_every);
                let every = if update_every == setup.update_every {
                    0
                } else {
                    update_every
                };
                return Started::Runs(Slot {
                    module,
                    name: def.name,
                    on_end: def.start.on_end(),
                    every: Every::new(every),
                    update_every,
                    last: None,
                    time: self.time,
                    failing: false,
                });
            }
            Ok(Ok(None)) => {}
            Ok(Err(Failure::Skip(why))) => {
                if first {
                    tracing::info!("not collected: {why}; it is tried again each minute");
                }
                return Started::Waits(self);
            }
            Ok(Err(Failure::Disable(why))) => {
                tracing::info!("not collected: {why}");
                setup.threads.disabled(def.name, why);
            }
            Ok(Err(Failure::End(ending))) => {
                tracing::info!("not collected: {ending}");
                setup.threads.end(ending);
            }
            Err(_) => {
                tracing::error!("not collected, because it has a bug");
                setup.threads.disabled(def.name, BUG.into());
            }
        }
        Started::Left
    }
}

/// Runs a loop on a thread of its own.
fn start_loop<X: Send + Sync + 'static>(
    thread: &str,
    def: &ModuleDef<X>,
    setup: &Arc<Setup<X>>,
    body: Body,
) {
    let shared = setup.clone();
    let on_end = def.start.on_end();
    let body = move |worker: &Worker| {
        let ended = catch_unwind(AssertUnwindSafe(|| body(worker)));
        // at the stop of the daemon the rows stay
        if (ended.is_err() || !worker.stop.is_set())
            && let Some(on_end) = on_end
        {
            on_end(&shared.shared);
        }
        if let Err(panic) = ended {
            std::panic::resume_unwind(panic);
        }
    };
    let threads = &setup.threads;
    threads.spawn(thread, def, false, Box::new(body));
}

/// The thread of some modules.
fn run<X: Send + Sync + 'static>(
    thread: &str,
    modules: &[ModuleDef<X>],
    setup: &Arc<Setup<X>>,
    sink: &Arc<dyn Sink>,
) {
    let stop = &setup.threads.stop;
    let mut slots = Vec::new();
    let mut waiting: Vec<Waiting<X>> = modules
        .iter()
        .map(|def| Waiting {
            def: *def,
            time: setup.threads.job(thread, def, false),
            tried_at: None,
        })
        .collect();
    let start_due = |waiting: &mut Vec<Waiting<X>>, slots: &mut Vec<Slot<X>>, now: Duration| {
        for one in std::mem::take(waiting) {
            if stop.is_set() || !one.is_due(now) {
                waiting.push(one);
                continue;
            }
            match one.start(thread, setup, now) {
                Started::Runs(slot) => slots.push(slot),
                Started::Waits(one) => waiting.push(one),
                Started::Left => {}
            }
        }
    };
    start_due(&mut waiting, &mut slots, uptime());

    let mut clock = Clock::new(setup.update_every);
    while !(slots.is_empty() && waiting.is_empty())
        && let Some(tick) = clock.wait(stop)
    {
        if waiting.iter().any(|one| one.is_due(tick.uptime)) {
            start_due(&mut waiting, &mut slots, tick.uptime);
        }
        slots.retain_mut(|slot| {
            let stays = stop.is_set() || slot.run(&setup.threads, &**sink, tick);
            if !stays && let Some(on_end) = slot.on_end {
                on_end(&setup.shared);
            }
            stays
        });
        sink.end_of_tick();
    }
}

impl<X> Running<X> {
    /// The time of each module that started.
    pub fn jobs(&self) -> Vec<Arc<JobTime>> {
        let jobs = lock(&self.setup.threads.jobs);
        let started = jobs.iter().filter(|job| job.has_started());
        started.cloned().collect()
    }

    /// Looks for modules that hang in a call, and logs each once.
    pub fn look_for_stuck(&self) -> Look {
        // the daemon waits as long for a plugin
        let least = Duration::from_secs(u64::from(self.setup.update_every) * 2);
        let jobs = lock(&self.setup.threads.jobs);
        let alive = || {
            jobs.iter()
                .filter(|job| !matches!(job.state(), State::Ended))
        };
        let mut next = self.patience.max(least);
        let mut stuck: Vec<&JobTime> = Vec::new();
        for job in alive() {
            let limit = job.patience.max(least);
            let left = limit.saturating_sub(job.running_for().unwrap_or_default());
            if !left.is_zero() {
                next = next.min(left);
                continue;
            }
            job.report(limit);
            stuck.push(job);
        }
        // a module waits for those that run before it on its thread
        let waits = |job: &JobTime| stuck.iter().any(|other| other.thread == job.thread);
        let mut modules = alive()
            .filter(|job| !job.is_helper && !matches!(job.state(), State::Waiting))
            .peekable();
        if modules.peek().is_some() && modules.all(|job| waits(job)) {
            let names: Vec<_> = stuck.iter().map(|job| job.module).collect();
            Look::AllStuck(names.join(", "))
        } else {
            Look::Again(next)
        }
    }

    /// Tells all threads to end when it is set, and says that somebody did.
    pub fn stopping(&self) -> &Arc<Stop> {
        &self.setup.threads.stop
    }
    /// All threads ended by themselves, because no module can work here any more. So it is too when no module was started.
    pub fn is_over(&self) -> bool {
        self.setup.threads.alive.load(Relaxed) == 0
    }
    /// Why modules do not run any more, as `name: reason, name: reason`. Empty when none said a reason.
    pub fn why_over(&self) -> String {
        let disabled = lock(&self.setup.threads.disabled);
        let reasons: Vec<String> = disabled
            .iter()
            .map(|(module, why)| format!("{module}: {why}"))
            .collect();
        reasons.join(", ")
    }
    /// The program has to end: a module said [`Failure::End`], or somebody [`Env::end_program`].
    pub fn ending(&self) -> Option<&Ending> {
        self.setup.threads.ending.get()
    }
    /// Waits for `time` at most: until the stop, until a module says that the program ends, or, unless it `goes_on` without
    /// them, until all threads ended.
    pub fn wait(&self, time: Duration, goes_on: bool) {
        let threads = &self.setup.threads;
        let nothing_new = || self.ending().is_none() && (goes_on || !self.is_over());
        threads.stop.sleep_while(time, nothing_new);
    }

    /// Ends all threads. Returns the names of those that are still busy after `patience`, as with a mount that hangs; they
    /// end when they can.
    pub fn stop(self, patience: Duration) -> Vec<String> {
        let threads = &self.setup.threads;
        threads.stop.set();
        let until = Instant::now() + patience;
        loop {
            // a thread may still start others
            let mut running = lock(&threads.running);
            let done = running.extract_if(.., |(_, thread)| thread.is_finished());
            for (_, thread) in done {
                let _ = thread.join();
            }
            if running.is_empty() || Instant::now() >= until {
                return running.iter().map(|(name, _)| name.clone()).collect();
            }
            drop(running);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemoryOptions, Recorder};

    struct Nothing;
    impl Module for Nothing {
        fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
            Ok(())
        }
    }

    #[test]
    fn a_start_that_failed_is_tried_again() {
        static FILE_IS_THERE: AtomicBool = AtomicBool::new(false);
        let def: ModuleDef = ModuleDef::new(
            "x.plugin",
            "x",
            Start::Module(|_| {
                if FILE_IS_THERE.load(Relaxed) {
                    Ok(Box::new(Nothing))
                } else {
                    Err(io::Error::from(io::ErrorKind::NotFound).into())
                }
            }),
        );
        let setup = Setup::bare(MemoryOptions::new([]), "".into(), 1);
        let running = start(&[], &setup, Recorder::new());
        let one = Waiting {
            def,
            time: setup.threads.job("T", &def, false),
            tried_at: None,
        };
        let at = Duration::from_secs;
        assert!(one.is_due(at(5)));
        let Started::Waits(one) = one.start("T", &setup, at(5)) else {
            panic!("it does not wait");
        };
        assert!(!one.is_due(at(64)) && one.is_due(at(65)));
        // it does not count among those that hang
        assert!(matches!(running.look_for_stuck(), Look::Again(_)));
        FILE_IS_THERE.store(true, Relaxed);
        assert!(matches!(one.start("T", &setup, at(65)), Started::Runs(_)));
    }
}
