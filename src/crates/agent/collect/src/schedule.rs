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
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use nd_base::Microseconds;

use crate::{Env, Options, Setup, Shared, Sink};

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
    /// Try again at the next tick. Errors of files become this with `?`.
    Skip(String),
    /// The module does not run again until the daemon starts again.
    Disable(String),
}

impl Failure {
    /// For `map_err`.
    pub fn disable(error: impl ToString) -> Self {
        Self::Disable(error.to_string())
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Skip(why) | Self::Disable(why) => f.write_str(why),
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

/// How a module runs. The functions make it: they read all options and open the files it cannot do without. Any failure of
/// them disables the module.
///
/// A module with rows for a Function also says how to take them away. That is done when it does not run again while the
/// daemon goes on: nothing would update them, and they would show their last values for good.
#[derive(Clone, Copy)]
pub enum Start {
    /// It is called at each tick.
    Module(StartModule),
    /// It has a loop of its own.
    Loop(StartLoop),
    /// [`Start::Module`], and what takes its rows away.
    ModuleWithRows(StartModule, fn(&Shared)),
    /// [`Start::Loop`], and what takes its rows away.
    LoopWithRows(StartLoop, fn(&Shared)),
}

/// Makes a module that is called at each tick.
pub type StartModule = fn(&Env) -> Result<Box<dyn Module>, Failure>;
/// Makes the loop of a module.
pub type StartLoop = fn(&Env) -> Result<Body, Failure>;

impl Start {
    /// What makes the module, when it is called at ticks.
    pub fn module(self) -> Option<StartModule> {
        match self {
            Self::Module(start) | Self::ModuleWithRows(start, _) => Some(start),
            Self::Loop(_) | Self::LoopWithRows(..) => None,
        }
    }

    fn on_end(self) -> Option<fn(&Shared)> {
        match self {
            Self::Module(_) | Self::Loop(_) => None,
            Self::ModuleWithRows(_, on_end) | Self::LoopWithRows(_, on_end) => Some(on_end),
        }
    }
}

/// The body of a thread.
pub type Body = Box<dyn FnOnce(&Worker) + Send>;

/// The entry of a module in the list that the daemon starts.
#[derive(Clone, Copy)]
pub struct ModuleDef {
    /// Its name in the options, and in the logs.
    pub name: &'static str,
    /// Its name in the charts of the daemon about itself.
    pub job: &'static str,
    /// The plugin and the module that the charts show.
    pub plugin: &'static str,
    pub module: &'static str,
    /// The section of the option `name` that switches it.
    pub switch_section: &'static str,
    pub enabled: bool,
    /// The section with its options; empty is `plugin:proc:` and the name.
    pub own_section: &'static str,
    /// Modules with the same thread run one after the other, in the order of the list.
    pub thread: &'static str,
    pub start: Start,
}

/// The section that switches the modules of `proc.plugin`.
const PROC_SECTION: &str = "plugin:proc";

impl ModuleDef {
    /// A module of `proc.plugin`, on the thread they share.
    pub const fn proc(name: &'static str, job: &'static str, start: Start) -> Self {
        Self {
            name,
            job,
            plugin: "proc.plugin",
            module: name,
            switch_section: PROC_SECTION,
            enabled: true,
            own_section: "",
            thread: "P[proc]",
            start,
        }
    }

    /// Whether the user left it on. `[plugins] proc` is above the switches of the modules of `proc.plugin`.
    pub(crate) fn is_on(&self, options: &dyn Options) -> bool {
        (self.switch_section != PROC_SECTION || options.boolean("plugins", "proc", true))
            && options.boolean(self.switch_section, self.name, self.enabled)
    }

    pub(crate) fn section(&self) -> String {
        if self.own_section.is_empty() {
            format!("plugin:proc:{}", self.name)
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
    /// It becomes readable when the stop is set, for `poll`. None when the process had no file descriptors left.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.signal.as_ref().map(|(here, _)| here.as_fd())
    }
}

/// How often and how long a module worked, for the charts of the daemon about itself.
pub struct JobTime {
    pub thread: String,
    pub job: &'static str,
    runs: AtomicU64,
    busy: AtomicU64,
    /// Microseconds of [`Tick::uptime`], or zero.
    since: AtomicU64,
}

impl JobTime {
    pub fn runs(&self) -> u64 {
        self.runs.load(Relaxed)
    }
    /// In total. It includes the run in progress, so a module that hangs shows.
    pub fn busy(&self) -> Duration {
        let done = Duration::from_micros(self.busy.load(Relaxed));
        match self.since.load(Relaxed) {
            0 => done,
            since => done + uptime().saturating_sub(Duration::from_micros(since)),
        }
    }
    fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let micros = |time: Duration| u64::try_from(time.as_micros()).unwrap_or(u64::MAX);
        self.since.store(micros(uptime()).max(1), Relaxed);
        let start = Instant::now();
        let result = work();
        self.since.store(0, Relaxed);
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
}

impl Threads {
    fn job(&self, thread: &str, job: &'static str) -> Arc<JobTime> {
        let time = Arc::new(JobTime {
            thread: thread.into(),
            job,
            runs: AtomicU64::new(0),
            busy: AtomicU64::new(0),
            since: AtomicU64::new(0),
        });
        lock(&self.jobs).push(time.clone());
        time
    }

    pub fn spawn(&self, name: &str, module: &ModuleDef, body: Body) {
        let Some(sink) = lock(&self.sink).clone() else {
            tracing::error!(source = "collector", "{name} started before the collectors");
            return;
        };
        let worker = Worker {
            stop: self.stop.clone(),
            sink,
            time: self.job(name, module.job),
        };
        self.start(name, module.name, move || body(&worker));
    }

    fn start(&self, name: &str, module: &'static str, body: impl FnOnce() + Send + 'static) {
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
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
    time: Arc<JobTime>,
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
        self.time.measure(|| work(&cx))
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
struct Slot {
    module: Box<dyn Module>,
    name: &'static str,
    on_end: Option<fn(&Shared)>,
    every: Every,
    update_every: u32,
    last: Option<Duration>,
    time: Arc<JobTime>,
    failing: bool,
}

impl Slot {
    /// False when it must not run again.
    fn run(&mut self, sink: &dyn Sink, tick: Tick) -> bool {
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
                return false;
            }
            Err(_) => {
                tracing::error!("disabled, because it has a bug");
                return false;
            }
        }
        true
    }
}

/// Collectors at work.
pub struct Running {
    setup: Arc<Setup>,
}

/// Starts the modules that the user did not switch off.
pub fn start(modules: &[ModuleDef], setup: &Arc<Setup>, sink: Arc<dyn Sink>) -> Running {
    *lock(&setup.threads.sink) = Some(sink.clone());
    let mut threads: Vec<(&'static str, Vec<ModuleDef>)> = Vec::new();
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
    Running {
        setup: setup.clone(),
    }
}

fn run(thread: &str, modules: &[ModuleDef], setup: &Arc<Setup>, sink: &Arc<dyn Sink>) {
    let mut slots = Vec::new();
    for def in modules {
        let env = setup.env(def);
        let _span =
            tracing::error_span!("collector", source = "collector", module = def.name).entered();
        let on_end = def.start.on_end();
        let started = catch_unwind(AssertUnwindSafe(|| match def.start {
            Start::Module(start) | Start::ModuleWithRows(start, _) => start(&env).map(Some),
            Start::Loop(start) | Start::LoopWithRows(start, _) => {
                // it shares its thread with nobody
                start(&env).map(|body| {
                    let setup = setup.clone();
                    env.spawn(thread, move |worker| {
                        let ended = catch_unwind(AssertUnwindSafe(|| body(worker)));
                        // at the stop of the daemon the rows stay
                        if (ended.is_err() || !worker.stop.is_set())
                            && let Some(on_end) = on_end
                        {
                            on_end(&setup.shared);
                        }
                        if let Err(panic) = ended {
                            std::panic::resume_unwind(panic);
                        }
                    });
                    None
                })
            }
        }));
        match started {
            Ok(Ok(Some(module))) => {
                let update_every = module.every().max(setup.update_every);
                let every = if update_every == setup.update_every {
                    0
                } else {
                    update_every
                };
                slots.push(Slot {
                    module,
                    name: def.name,
                    on_end,
                    every: Every::new(every),
                    update_every,
                    last: None,
                    time: setup.threads.job(thread, def.job),
                    failing: false,
                });
            }
            Ok(Ok(None)) => {}
            Ok(Err(Failure::Skip(why) | Failure::Disable(why))) => {
                tracing::info!("not collected: {why}");
            }
            Err(_) => tracing::error!("not collected, because it has a bug"),
        }
    }

    let stop = &setup.threads.stop;
    let mut clock = Clock::new(setup.update_every);
    while !slots.is_empty()
        && let Some(tick) = clock.wait(stop)
    {
        slots.retain_mut(|slot| {
            let stays = stop.is_set() || slot.run(&**sink, tick);
            if !stays && let Some(on_end) = slot.on_end {
                on_end(&setup.shared);
            }
            stays
        });
    }
}

impl Running {
    /// The time of each module.
    pub fn jobs(&self) -> Vec<Arc<JobTime>> {
        lock(&self.setup.threads.jobs).clone()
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
    use crate::{
        MemoryOptions, Reading, Recorder, modules,
        modules::{cgroups, diskspace, diskstats},
        network_interfaces::Row,
    };

    /// A row for each Function of the collectors.
    fn publish(env: &Env) {
        let shared = &env.setup.shared;
        shared.network_interfaces.publish(&mut vec![Row {
            name: "eth0".into(),
            is_virtual: false,
            in_container: false,
            carrier_up: true,
            operstate: "up",
            duplex: "full",
            speed: None,
            mtu: None,
            traffic: Arc::default(),
        }]);
        shared.block_devices.put(
            "sda",
            diskstats::Source {
                device: "sda".into(),
                kind: "physical",
                id: None,
                model: None,
                serial: None,
                readings: std::array::from_fn(|_| Reading::NONE),
            },
        );
        shared.mount_points.put(
            "/",
            diskspace::Source {
                mount_point: "/".into(),
                filesystem: "ext4".into(),
                root: "/".into(),
                readings: std::array::from_fn(|_| Reading::NONE),
            },
        );
        shared.cgroup_rows.put("box", cgroups::Row::empty());
    }

    /// The modules that have rows, in the order of [`rows`].
    const WITH_ROWS: [&str; 4] = ["/proc/net/dev", "/proc/diskstats", "diskspace", "cgroups"];

    /// Which of them have a row.
    fn rows(setup: &Setup) -> [bool; 4] {
        let shared = &setup.shared;
        let network = shared.network_interfaces.table("here", 1, 0);
        [
            String::from_utf8_lossy(&network).contains("eth0"),
            !shared.block_devices.rows().is_empty(),
            !shared.mount_points.rows().is_empty(),
            !shared.cgroup_rows.rows().is_empty(),
        ]
    }

    /// Publishes at its first tick and does at the second what `END` says.
    struct Ends<const END: u8>(Env, bool);

    impl<const END: u8> Module for Ends<END> {
        fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
            if !std::mem::replace(&mut self.1, true) {
                publish(&self.0);
                return Ok(());
            }
            match END {
                0 => Ok(()),
                1 => Err(Failure::Disable("no more".into())),
                _ => panic!("a bug of the test"),
            }
        }
    }

    fn module<const END: u8>(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Ends::<END>(env.clone(), false)))
    }

    fn looping<const PANIC: bool>(env: &Env) -> Result<Body, Failure> {
        let env = env.clone();
        Ok(Box::new(move |_| {
            publish(&env);
            assert!(!PANIC, "a bug of the test");
        }))
    }

    fn definition(name: &str) -> &'static ModuleDef {
        modules::ALL.iter().find(|def| def.name == name).unwrap()
    }

    /// Runs the module `name` of the daemon until `done`, with a start of the test in place of its own. `start_it` gets what
    /// takes the rows of the module away. Returns what has rows after the stop.
    fn rows_after(
        name: &str,
        start_it: impl Fn(fn(&Shared)) -> Start,
        done: impl Fn(&Setup, &Running) -> bool,
    ) -> [bool; 4] {
        let setup = Setup::with_lxc(MemoryOptions::new([]), "/nonexistent".into(), 1, false);
        let def = definition(name);
        let def = ModuleDef {
            start: start_it(def.start.on_end().unwrap()),
            enabled: true,
            ..*def
        };
        let running = start(&[def], &setup, Recorder::new());
        let until = Instant::now() + Duration::from_secs(30);
        while !done(&setup, &running) {
            assert!(Instant::now() < until, "{name} did not get there");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(running.stop(Duration::from_secs(30)).is_empty());
        rows(&setup)
    }

    #[test]
    fn each_module_takes_its_own_rows_away_when_it_ends() {
        let with_rows: Vec<&str> = modules::ALL
            .iter()
            .filter(|def| def.start.on_end().is_some())
            .map(|def| def.name)
            .collect();
        let mut expected = WITH_ROWS;
        expected.sort_unstable();
        let mut found = with_rows.clone();
        found.sort_unstable();
        assert_eq!(found, expected);

        std::thread::scope(|scope| {
            for name in with_rows {
                scope.spawn(move || {
                    let others = WITH_ROWS.map(|other| other != name);
                    let gone = |setup: &Setup, _: &Running| rows(setup) == others;
                    let start_it = |on_end| Start::ModuleWithRows(module::<1>, on_end);
                    assert_eq!(rows_after(name, start_it, gone), others, "{name}");
                });
            }
        });
    }

    #[test]
    fn rows_go_however_a_module_ends_and_stay_at_the_stop() {
        const OTHERS: [bool; 4] = [false, true, true, true];
        let ran_twice = |_: &Setup, running: &Running| running.jobs().iter().any(|j| j.runs() >= 2);
        let gone = |setup: &Setup, _: &Running| rows(setup) == OTHERS;
        let name = WITH_ROWS[0];
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let start_it = |on_end| Start::ModuleWithRows(module::<0>, on_end);
                assert_eq!(rows_after(name, start_it, ran_twice), [true; 4]);
            });
            type OfTest = fn(fn(&Shared)) -> Start;
            let ends: [OfTest; 3] = [
                |on_end| Start::ModuleWithRows(module::<2>, on_end),
                |on_end| Start::LoopWithRows(looping::<false>, on_end),
                |on_end| Start::LoopWithRows(looping::<true>, on_end),
            ];
            for start_it in ends {
                scope.spawn(move || assert_eq!(rows_after(name, start_it, gone), OTHERS));
            }
        });
    }
}
