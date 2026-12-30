// SPDX-License-Identifier: GPL-3.0-or-later
//! The start of the process, while it has one thread.
//!
//! What must come before threads is here, in this order, and why it is this order:
//!
//! 1. The logger, so that everything after it is logged. Until netdata.conf is read it writes to stderr.
//! 2. The command line and netdata.conf.
//! 3. The lock of the lib directory: a second daemon ends here, before it touches a file of the first. C has no such
//!    lock: there the second one finds the port taken, after it replaced the status file of the first.
//! 4. The status file. From here on, every way to die leaves a record.
//! 5. The check of the last exit, which may send a report. That is before what can fail, because a start that always
//!    fails would never report why.
//! 6. The directories, then the sockets, which can need root for a port below 1024.
//! 7. The daemon goes to the background, and becomes the user it runs as. `fork()` copies only the calling thread.
//! 8. The runtime with its threads, which all have the credentials, the limits and the scheduling of the process.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use nd_log::{Logger, fatal};
use nd_status_file::ExitReason;
use nd_system_info::timezone::Timezone;
use nix::sys::signal::Signal;

use crate::cmdline::{self, Launch, Outcome};
use crate::directories::{self, Lock};
use crate::parts::web;
use crate::privileges::{self, Account, Owned};
use crate::settings::Settings;
use crate::status::{Guid, StatusFile, now_ut};
use crate::{commands, daemon, environment, init, protocol, report, sys};

/// Files of this run that nobody may find after it.
#[derive(Clone, Default)]
pub struct Leftovers(Arc<Mutex<Vec<PathBuf>>>);

impl Leftovers {
    pub fn add(&self, path: &Path) {
        let mut paths = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        paths.push(path.to_path_buf());
    }

    pub fn remove(&self) {
        let mut paths = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for path in paths.drain(..) {
            commands::remove(&path);
        }
    }
}

/// Logs the steps of the start and writes them to the status file: a start that dies tells where.
pub struct StartupSteps {
    status: Arc<StatusFile>,
    current: Option<&'static str>,
    since: Instant,
    pub started: Instant,
}

impl StartupSteps {
    fn new(status: Arc<StatusFile>, started: Instant) -> Self {
        Self {
            status,
            current: None,
            since: started,
            started,
        }
    }

    pub fn next(&mut self, step: &'static str) {
        match self.current.replace(step) {
            Some(done) => tracing::info!(
                "NETDATA STARTUP: in {:7} ms, {done} - next: {step}",
                self.since.elapsed().as_millis()
            ),
            None => tracing::info!("NETDATA STARTUP: next: {step}"),
        }
        self.since = Instant::now();
        self.status.startup_step(step);
    }
}

/// What the start prepared, for the parts.
pub struct Ground {
    pub settings: Settings,
    pub logger: Logger,
    pub status: Arc<StatusFile>,
    pub guid: Guid,
    pub run_dir: PathBuf,
    pub home: PathBuf,
    /// `TZ` of the children.
    pub tz: String,
    pub timezone: Timezone,
    /// Where `netdatacli` finds the daemon.
    pub socket: PathBuf,
    pub web: web::Bound,
    pub leftovers: Leftovers,
    pub steps: StartupSteps,
}

/// How long the threads of the runtime may take to run, after the system has accepted to make them.
const WORKERS_START: Duration = Duration::from_secs(20);

thread_local! {
    static BUILDING_RUNTIME: Cell<bool> = const { Cell::new(false) };
}

/// Ends a daemon that cannot have its threads.
fn no_threads(status: Option<&StatusFile>, why: String) -> ! {
    tracing::error!("Cannot start the threads of the daemon: {why}");
    // a fatal error takes a stack trace, which can hang without memory: the status file takes a stored one instead for a
    // message that ends like this
    if let Some(status) = status {
        status.panicked(why, String::new());
    }
    fatal!("The runtime of the daemon failed or panicked");
}

/// Logs a panic with its stack trace, and keeps the trace for the status file. The thread may survive it: some parts
/// catch the panics of their modules. Those that nobody catches end the daemon, see [`crate::frame`] and [`main`].
fn log_panics(status: Arc<OnceLock<Arc<StatusFile>>>) {
    std::panic::set_hook(Box::new(move |panic| {
        // tokio panics when a thread cannot start, and unwinding would wait for those that did, without end. Before the
        // trace, which needs memory that may not be there.
        if BUILDING_RUNTIME.get() {
            no_threads(status.get().map(Arc::as_ref), panic.to_string());
        }
        let trace = nd_status_file::trace::here();
        tracing::error!(stack_trace = trace, "{panic}");
        if let Some(status) = status.get() {
            status.panicked(panic.to_string(), trace);
        }
    }));
}

pub fn main() -> ExitCode {
    let started = Instant::now();
    let arguments: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if !cmdline::keeps_open_files(&arguments) {
        sys::close_inherited_files(cmdline::open_configuration(arguments.clone()));
    }
    let variable = |name: &str| std::env::var(name).ok();
    let invocation = nd_log::invocation_id(
        variable("NETDATA_INVOCATION_ID").as_deref(),
        variable("INVOCATION_ID").as_deref(),
    );
    let logger = Logger::new("netdata", invocation);
    if let Err(e) = logger.install() {
        eprintln!("Cannot log: {e}");
        return ExitCode::FAILURE;
    }
    if let Err(e) = sys::ignore(Signal::SIGPIPE) {
        tracing::error!("Cannot ignore SIGPIPE: {e}");
    }
    let launch = match cmdline::parse(arguments) {
        Outcome::Run(launch) => *launch,
        Outcome::Exit(code) => return ExitCode::from(code),
    };
    init::stay_behind();
    // only now: what the command line asks for instead of the daemon ends on these as every program does
    if let Err(e) = sys::survive_signals() {
        tracing::error!("Cannot handle signals: {e}");
    }
    let known = Arc::new(OnceLock::new());
    log_panics(known.clone());
    let run = std::panic::AssertUnwindSafe(|| {
        // held as long as the process lives
        let (ground, _lock) = prepare(launch, logger, invocation, started, &known);
        run(ground)
    });
    match std::panic::catch_unwind(run) {
        Ok(code) => code,
        Err(_) => fatal!("the main thread panicked"),
    }
}

/// The file in `[options,...@]output`, if the output is one.
fn log_file(setting: &str) -> Option<&Path> {
    let output = setting
        .rsplit_once('@')
        .map_or(setting, |(_, output)| output);
    Some(Path::new(output)).filter(|path| path.is_absolute())
}

/// Reads the standard input from nowhere: a terminal must not be able to stop the daemon.
fn close_stdin() {
    let nothing = std::fs::File::open("/dev/null");
    let done = nothing.and_then(|null| Ok(nix::unistd::dup2_stdin(&null)?));
    if let Err(e) = done {
        tracing::error!("Cannot replace the standard input by /dev/null: {e}");
    }
}

fn prepare(
    launch: Launch,
    logger: Logger,
    invocation: [u8; 16],
    started: Instant,
    known: &OnceLock<Arc<StatusFile>>,
) -> (Ground, Lock) {
    close_stdin();
    let variable = |name: &str| std::env::var(name).ok();
    let invocation_text = uuid::Uuid::from_bytes(invocation).simple().to_string();

    directories::make_early(&launch.startup.directories);
    let settings = Settings::load(launch.config, launch.cloud, launch.facts, launch.startup);
    logger.set_flood_protection_enabled(false);
    let logs = settings.log_settings();
    let account = Account::find(&settings.run_as_user);
    let user = account.uid();
    if let Some(user) = user {
        logger.will_run_as(user);
    }
    logger.configure(&logs);
    if !nix::unistd::geteuid().is_root() {
        sys::log_crashes_to(log_file(&logs.daemon));
    }

    let dirs = &settings.directories;
    let mut lock = directories::lock(&dirs.lib);
    if matches!(lock, Lock::Busy) {
        // the files of these directories belong to the other one, the status file too
        fatal!(
            "Another netdata runs with the directory '{}'.",
            dirs.lib.display()
        );
    }

    let (status, guid) = StatusFile::open(&settings, invocation, user);
    // only the first one is ever set
    let _ = known.set(status.clone());
    let leftovers = Leftovers::default();
    let mut steps = StartupSteps::new(status.clone(), started);

    steps.next("signals");
    status.watch_signals();
    logger.set_fatal_hook({
        let status = status.clone();
        let leftovers = leftovers.clone();
        move |fatal| {
            status.record_fatal(fatal);
            leftovers.remove();
            // the other threads still run: nothing they use may be torn down
            sys::exit_now(1)
        }
    });

    steps.next("run dir");
    let run_dir = protocol::run_dir(
        variable("NETDATA_RUN_DIR").as_deref(),
        Some(user.unwrap_or_else(|| nix::unistd::geteuid().as_raw())),
    );
    let Some(run_dir) = run_dir else {
        fatal!("Cannot find or create a directory for the files of this run.");
    };
    // collectors look for these two in the environment of the daemon, as the services of systemd have them
    for (name, value) in [
        ("NETDATA_RUN_DIR", run_dir.as_os_str()),
        ("NETDATA_INVOCATION_ID", invocation_text.as_ref()),
    ] {
        if !sys::set_environment(name, value) {
            tracing::error!("Cannot set {name} for the collectors: there are threads already");
        }
    }
    privileges::raise_open_files();

    steps.next("crash reports");
    status.check_last_exit(&settings, &report::url(variable(report::URL_VARIABLE)));

    steps.next("environment for plugins");
    if let Err(problem) = directories::require_all(dirs) {
        fatal!("{problem}");
    }
    if matches!(lock, Lock::Unavailable) {
        // the directory is there now
        lock = directories::lock(&dirs.lib);
        if matches!(lock, Lock::Unavailable) {
            tracing::error!(
                "Cannot lock the directory '{}': nothing keeps a second netdata out of it.",
                dirs.lib.display()
            );
        }
    }

    steps.next("cd to user config dir");
    if let Err(e) = std::env::set_current_dir(&dirs.config) {
        fatal!(
            "Cannot change directory to '{}': {e}",
            dirs.config.display()
        );
    }

    steps.next("timezone");
    let tz = environment::tz(&settings);
    let now_s = i64::try_from(now_ut() / 1_000_000).unwrap_or(0);
    let timezone = environment::timezone(&settings, &tz, now_s);
    status.tell(|now| now.timezone.clone_from(&timezone.name));
    sys::tune_malloc(settings.malloc.arena_max, settings.malloc.trim_threshold);

    // the last two have files that an earlier run as another user made
    let others = [
        settings.registry_dir(),
        dirs.lib.join("config"),
        dirs.lib.join("bearer_tokens"),
    ];
    // while whoever starts the daemon still sees how that ends
    account.check_links(dirs, &run_dir, &others);

    let web = if settings.has_web_server() {
        steps.next("web server sockets");
        let bound = privileges::with_open_modes(|| {
            let config = nd_http::Config {
                user,
                ..settings.web_server()
            };
            web::Bound::open(config, settings.web_limits())
        });
        match bound {
            Ok(web) => web,
            Err(e) => {
                status.exit.add(ExitReason::ALREADY_RUNNING);
                fatal!("{e}");
            }
        }
    } else {
        web::Bound::default()
    };

    steps.next("become daemon");
    if !launch.foreground {
        privileges::detach(|part| {
            status.startup_step(&format!("become daemon - {part}"));
        });
        nd_log::let_go_of_stderr();
    }
    let pid_file = launch.pid_file.as_deref().and_then(|path| {
        status.startup_step("become daemon - write pid");
        let file = privileges::write_pid_file(path, user)?;
        leftovers.add(path);
        Some(file)
    });
    privileges::restrict_new_files();
    status.startup_step("become daemon - oom");
    privileges::adjust_oom_score(&settings.config, variable("OOMScoreAdjust").as_deref());
    status.startup_step("become daemon - sched");
    privileges::set_scheduling(&settings.config);
    status.startup_step("become daemon - user");
    account.become_it(&Owned {
        directories: dirs,
        run_dir: &run_dir,
        others: &others,
        pid_file: pid_file.as_ref(),
        logger: &logger,
    });
    // until here a crash is told of on stderr
    sys::log_crashes_to(privileges::crash_log(log_file(&logs.daemon)));
    tracing::info!("netdata started on pid {}.", std::process::id());

    steps.next("home");
    let home = privileges::home_of_user().unwrap_or_else(|| dirs.cache.clone());
    let home = crate::settings::directories::home(&settings.config, &home);

    let socket = protocol::socket_path(variable("NETDATA_PIPENAME"), &run_dir);
    let ground = Ground {
        settings,
        logger,
        status,
        guid,
        run_dir,
        home,
        tz,
        timezone,
        socket,
        web,
        leftovers,
        steps,
    };
    (ground, lock)
}

fn run(ground: Ground) -> ExitCode {
    // no fork() comes after this: a copy of the process would have no writers
    if let Err(e) = ground.logger.start_writers() {
        tracing::error!(
            "Cannot start the threads that write the logs, a slow disk will hold the daemon up: {e}"
        );
    }
    let threads = ground.settings.threads;
    let started = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&started);
    BUILDING_RUNTIME.set(true);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads.cpus.max(1))
        .max_blocking_threads(threads.worker_threads.max(1))
        .thread_stack_size(usize::try_from(threads.stack_size).unwrap_or(1 << 20))
        .thread_name("WORKER")
        .on_thread_start(move || {
            count.fetch_add(1, Relaxed);
        })
        .enable_all()
        .build();
    BUILDING_RUNTIME.set(false);
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(e) => fatal!("Cannot start the threads of the daemon: {e}"),
    };
    // tokio keeps silent about workers that the system refused, and work given to them would wait without end
    let workers = threads.cpus.max(1);
    let deadline = Instant::now() + WORKERS_START;
    while started.load(Relaxed) < workers {
        if Instant::now() > deadline {
            let why = format!("{} of {workers} run", started.load(Relaxed));
            no_threads(Some(&ground.status), why);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let complete = runtime.block_on(daemon::run(ground));
    if !complete {
        // something hangs, and the runtime would wait for it
        sys::exit_now(0);
    }
    // a request that still reads from a disk that does not answer must not keep the daemon
    runtime.shutdown_timeout(Duration::from_secs(1));
    ExitCode::SUCCESS
}
