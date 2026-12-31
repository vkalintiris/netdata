// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    fs::File,
    io,
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use nd_collect_framework::{
    IniOptions, Look, MemoryOptions, ModuleDef, Options, Setup, Stop, start,
};

use crate::{
    Environment, Functions, Output, PluginSink, Unknown, arguments, functions, input, process,
};

/// The daemon gives up a plugin that is silent for two minutes.
const LONGEST_SILENCE: Duration = Duration::from_secs(60);
/// The daemon waits for three seconds before it sends signals.
const PATIENCE: Duration = Duration::from_secs(2);
/// What the orderly end may take in all. It hangs when the daemon does not read, or in a library.
const LAST: Duration = Duration::from_millis(2500);
/// After this time programs start again that use libraries which may leak.
pub const FOUR_HOURS: Duration = Duration::from_secs(4 * 3600);

/// What a program is. Give what differs: `About { name: "x.plugin", ..About::DEFAULT }`.
#[derive(Clone, Copy, Debug)]
pub struct About {
    /// As `perf.plugin`.
    pub name: &'static str,
    pub version: &'static str,
    /// One line for the usage.
    pub summary: &'static str,
    /// The lines of the usage about its own arguments, each with its end of line.
    pub options: &'static str,
    pub unknown: Unknown,
    /// The least seconds between samples.
    pub every: u32,
    /// Variables it needs besides those of the daemon. All others are removed at the start.
    pub variables: &'static [&'static str],
    /// The program ends after this time, and the daemon starts it again.
    pub restart_after: Option<Duration>,
}

impl About {
    pub const DEFAULT: Self = Self {
        name: "",
        version: match option_env!("NETDATA_BUILD_VERSION") {
            Some(version) => version,
            None => concat!("v", env!("CARGO_PKG_VERSION")),
        },
        summary: "A data collection plugin of Netdata",
        options: "",
        unknown: Unknown::Refuse,
        every: 1,
        variables: &[],
        restart_after: None,
    };
}

/// Why a program ends before the daemon wants it.
///
/// After [`End::Disable`] the daemon does not start it again before its own next start. After another failure it does, ten
/// intervals later, when the plugin had sent samples in this run; when not, it is disabled too. After `Ok` it starts again,
/// also without samples, but not for ever.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// It cannot work on this machine. Status 1.
    Disable(String),
    /// Status 1.
    Failed(String),
    /// The arguments are wrong: the reason. Status 1. Without a reason somebody asked for the usage: status 0.
    Usage(String),
    /// A failure with a status of its own.
    Status(u8, String),
    /// Text that somebody asked for, as the version. Status 0.
    Answer(String),
}

impl End {
    pub fn disable(reason: impl ToString) -> Self {
        Self::Disable(reason.to_string())
    }
    pub fn failed(reason: impl ToString) -> Self {
        Self::Failed(reason.to_string())
    }
}

/// A plugin that started: it logs where the daemon wants it, ends when the daemon says so, and has nothing of its caller
/// but [`Plugin::environment`] and the arguments.
pub struct Plugin {
    pub about: About,
    pub environment: Environment,
    /// Where the `/` of the host is; empty when it is `/`.
    pub host_prefix: PathBuf,
    /// Seconds between samples. The daemon gives it as an argument.
    pub update_every: u32,
    /// The argument `debug`, or the level of the logs of the daemon.
    pub debug: bool,
    /// What modules read with [`Env::options`](nd_collect_framework::Env::options). Nobody sets any, unless
    /// [`Plugin::read_options`] reads them from a file.
    pub options: Arc<dyn Options>,
    /// The way to the daemon. Everything goes there: what a library prints to stdout goes to stderr.
    pub output: Arc<Output>,
    /// Set when the program has to end. Work before [`Plugin::collect`] that takes long should look at it.
    pub stop: Arc<Stop>,
    logger: nd_log::Logger,
    started: Instant,
    /// For the end that does not wait.
    has_failed: Arc<AtomicBool>,
}

/// Runs a plugin. It must be the first thing in `main`: it removes the environment, which is not safe when there are other
/// threads, and refuses to go on when there are.
///
/// `body` prepares what the plugin needs and gives control to [`Plugin::collect`]. The status is 0 when it returns `Ok`.
pub fn run(about: &About, body: impl FnOnce(Plugin) -> Result<(), End>) -> ! {
    let environment = Environment::read(about.variables);
    if process::leave_nothing_of_the_caller(environment.is_privileged()).is_err() {
        // with what a caller may have left, not even a log is opened
        eprintln!("this plugin of Netdata cannot get rid of the environment of its caller");
        process::end_now(1);
    }
    let logger = log(about, &environment);
    let plugin = take_stdout()
        .map_err(End::failed)
        .and_then(|(stdout, stop)| prepare(about, environment, stdout, stop, logger));
    let code = match plugin {
        Ok(plugin) => {
            let output = plugin.output.clone();
            finish(about, body(plugin), Some(&output))
        }
        Err(end) => finish(about, Err(end), None),
    };
    // what waits in a system call is not waited for, and what is left to log is written
    std::process::exit(code)
}

/// The stdout of the program, and a stop for its loss. From now on the descriptor of stdout is stderr, so that nothing that a
/// library prints gets between the lines of the protocol.
fn take_stdout() -> io::Result<(File, Arc<Stop>)> {
    let stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    nix::unistd::dup2_stdout(io::stderr())?;
    Ok((stdout, Arc::default()))
}

fn log(about: &About, environment: &Environment) -> nd_log::Logger {
    let id = nd_log::invocation_id(
        environment.get("NETDATA_INVOCATION_ID"),
        environment.get("INVOCATION_ID"),
    );
    let logger = nd_log::Logger::new(about.name, id);
    // it fails only when there is one already
    let _ = logger.install();
    configure(&logger, environment, false);
    std::panic::set_hook(Box::new(|panic| tracing::error!("a bug: {panic}")));
    logger
}

fn configure(logger: &nd_log::Logger, environment: &Environment, debug: bool) {
    let variable = |name: &str| environment.for_logs(name).map(str::to_owned);
    let mut settings = nd_log::Settings::of_plugin(variable, stderr_is_journal(environment));
    if debug {
        settings.level = "debug".into();
    }
    logger.configure(&settings);
}

fn stderr_is_journal(environment: &Environment) -> bool {
    let Some(stream) = environment.get("JOURNAL_STREAM") else {
        return false;
    };
    let stderr = io::stderr().as_fd().try_clone_to_owned();
    let meta = stderr.and_then(|fd| File::from(fd).metadata());
    meta.is_ok_and(|meta| stream == format!("{}:{}", meta.dev(), meta.ino()))
}

fn prepare(
    about: &About,
    environment: Environment,
    stdout: File,
    stop: Arc<Stop>,
    logger: nd_log::Logger,
) -> Result<Plugin, End> {
    input::stop_at_signals(&stop).map_err(End::failed)?;
    let has_failed = Arc::default();
    end_for_sure(&stop, &has_failed).map_err(End::failed)?;
    let host_prefix = environment.host_prefix().map_err(End::Failed)?;
    let given = environment
        .get("NETDATA_UPDATE_EVERY")
        .and_then(|every| every.parse().ok());
    Ok(Plugin {
        about: *about,
        host_prefix,
        update_every: given.unwrap_or(1).max(about.every).max(1),
        debug: environment.get("NETDATA_LOG_LEVEL") == Some("debug"),
        options: MemoryOptions::new([]),
        output: Output::new(stdout, stop.clone()),
        stop,
        environment,
        logger,
        started: Instant::now(),
        has_failed,
    })
}

/// Ends the process some time after the stop, whatever hangs. The thread takes no lock that others hold for long.
fn end_for_sure(stop: &Arc<Stop>, has_failed: &Arc<AtomicBool>) -> io::Result<()> {
    let (stop, has_failed) = (stop.clone(), has_failed.clone());
    std::thread::Builder::new()
        .name("END".into())
        .spawn(move || {
            while stop.sleep(Duration::from_secs(3600)) {}
            std::thread::sleep(LAST);
            process::end_now(has_failed.load(Relaxed).into());
        })?;
    Ok(())
}

/// Tells why it ends, to those who have to know. Returns the exit status.
fn finish(about: &About, end: Result<(), End>, output: Option<&Output>) -> i32 {
    let Err(end) = end else { return 0 };
    match end {
        End::Answer(text) => {
            if let Some(output) = output {
                output.send(text.as_bytes());
            }
            0
        }
        End::Usage(reason) => {
            // without a reason, somebody asked for it
            let is_error = !reason.is_empty();
            if is_error {
                tracing::error!("{reason}");
            }
            eprintln!("{}", arguments::usage(about));
            is_error.into()
        }
        End::Failed(reason) => {
            tracing::error!("{reason}");
            1
        }
        End::Status(status, reason) => {
            tracing::error!("{reason}");
            status.into()
        }
        End::Disable(reason) => {
            tracing::error!("{reason}");
            if let Some(output) = output {
                output.send(b"DISABLE\n");
            }
            1
        }
    }
}

impl Plugin {
    /// Reads the arguments that all plugins have: the seconds between samples, `debug`, `version` and `help`. `own` gets each
    /// one first, with those after it: true when it took it, false when it does not know it, and the reason when it is wrong.
    ///
    /// ```no_run
    /// # fn body(mut plugin: nd_plugin::Plugin) -> Result<(), nd_plugin::End> {
    /// let mut limit = 100;
    /// plugin.arguments(|argument, more| match argument {
    ///     "--limit" => {
    ///         let value = more.next().ok_or("needs a number")?;
    ///         limit = value.parse().map_err(|_| "is not a number")?;
    ///         Ok(true)
    ///     }
    ///     _ => Ok(false),
    /// })?;
    /// # Ok(()) }
    /// ```
    pub fn arguments(
        &mut self,
        own: impl FnMut(&str, &mut dyn Iterator<Item = String>) -> Result<bool, String>,
    ) -> Result<(), End> {
        let given = std::env::args_os()
            .skip(1)
            .map(|argument| argument.to_string_lossy().into_owned());
        let common = arguments::parse(&self.about, given, own)?;
        if let Some(every) = common.every {
            let least = self.about.every.max(1);
            if (1..least).contains(&every) {
                tracing::warn!("cannot collect every {every} seconds, using {least}");
            }
            self.update_every = every.max(least);
        }
        if common.debug {
            self.debug = true;
            configure(&self.logger, &self.environment, true);
        }
        Ok(())
    }

    /// Reads the options of an ini file, that of the user or else the one that came with Netdata. False when there is none:
    /// then all options have their defaults.
    pub fn read_options(&mut self, file: &str) -> bool {
        let config = nd_config::Config::new();
        let found = self.environment.config_file(file);
        let is_read = found.is_some_and(|path| config.load(&path, false));
        self.options = Arc::new(IniOptions(Arc::new(config)));
        is_read
    }

    /// Runs the modules at ticks, and returns when the daemon wants the plugin to end. `shared` is what the modules share; `()` without.
    ///
    /// When no module can work here, the plugin disables itself.
    pub fn collect<X: Send + Sync + 'static>(
        self,
        modules: &[ModuleDef<X>],
        shared: X,
    ) -> Result<(), End> {
        self.work(modules, shared, |plugin, _| {
            input::stop_at_quit(&plugin.stop)?;
            Ok(None)
        })
    }

    /// As [`Plugin::collect`], and offers Functions. `functions` gets what the modules share, for the closures that answer.
    /// The daemon hears of them when the modules run. With Functions the plugin goes on also without any module.
    pub fn collect_and_answer<X: Send + Sync + 'static>(
        self,
        modules: &[ModuleDef<X>],
        shared: X,
        functions: impl FnOnce(&Arc<Setup<X>>) -> Functions,
    ) -> Result<(), End> {
        self.work(modules, shared, |plugin, setup| {
            let functions = functions(setup);
            if functions.all.is_empty() {
                input::stop_at_quit(&plugin.stop)?;
                return Ok(None);
            }
            let (output, stop) = (plugin.output.clone(), plugin.stop.clone());
            let setup = setup.clone();
            let give_up = move |why| setup.end_program(why);
            functions::start(plugin.about.name, functions, output, stop, give_up).map(Some)
        })
    }

    /// `listen` reads stdin. It is a parameter so that only programs with Functions contain what those need.
    fn work<X: Send + Sync + 'static>(
        self,
        modules: &[ModuleDef<X>],
        shared: X,
        listen: impl FnOnce(&Self, &Arc<Setup<X>>) -> io::Result<Option<functions::Serving>>,
    ) -> Result<(), End> {
        let setup = Setup::new(
            self.options.clone(),
            self.host_prefix.clone(),
            self.update_every,
            self.environment.of_children().into(),
            shared,
            self.stop.clone(),
        );
        let sink = PluginSink::new(self.output.clone(), self.update_every);
        let running = start(modules, &setup, sink);

        let serving = listen(&self, &setup).map_err(End::failed)?;
        let has_functions = serving.is_some();
        let mut end = Ok(());
        while !self.stop.is_set() {
            if let Some(why) = running.failed() {
                end = Err(End::failed(why));
                break;
            }
            let look = match running.look_for_stuck() {
                Look::Again(time) => time,
                // silence would tell the daemon the same, later
                Look::AllStuck(modules) => {
                    end = Err(End::failed(format!("nothing works any more: {modules}")));
                    break;
                }
            };
            if !has_functions && running.is_over() {
                end = Err(End::disable("there is nothing to collect here"));
                break;
            }
            let age = self.started.elapsed();
            let left = match self.about.restart_after {
                Some(after) if age >= after => {
                    tracing::info!("ending to be started again");
                    break;
                }
                Some(after) => after - age,
                None => Duration::MAX,
            };
            let silent = self.output.silent_for();
            if silent >= LONGEST_SILENCE {
                self.output.keep_alive();
                continue;
            }
            let pause = left.min(LONGEST_SILENCE - silent).min(look);
            // Functions stay when the modules end
            running.wait(pause, has_functions);
        }

        self.has_failed.store(end.is_err(), Relaxed);
        self.stop.set();
        let until = Instant::now() + PATIENCE;
        let busy = running.stop(PATIENCE);
        if !busy.is_empty() {
            tracing::warn!("still busy at the end: {}", busy.join(", "));
        }
        if let Some(serving) = serving {
            (serving.finish)();
            // calls that are under way get their answer
            let _ = serving
                .finished
                .recv_timeout(until.saturating_duration_since(Instant::now()));
        }
        self.output.flush();
        end
    }
}
