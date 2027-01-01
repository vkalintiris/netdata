// SPDX-License-Identifier: GPL-3.0-or-later
//! The `tracing` layer: it gathers the fields of an event and of its spans and writes them to their source.

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::thread::LocalKey;
use std::time::Instant;

#[cfg(unix)]
use nd_files::Owner;
use nd_text::uuid::{Uuid, unparse_lower_compact};
use tracing::field::{Field as TracingField, Visit};
use tracing::span::{Attributes, Id, Record as SpanRecord};
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;

use crate::config::{Config, Output, Settings};
use crate::fatal::{self, Fatal};
use crate::field::{Collect, Field, Record, UNLIMITED, Value};
use crate::flood::Window;
use crate::format;
use crate::queue::{OF_PROCESS, Queue, Queues, STALL, Work};
use crate::system::{self, Connection, LogFile, StreamState};
use crate::types::{Format, Priority, Source, msgid};

type Hook = Box<dyn Fn(&Fatal) + Send + Sync>;

enum Sink {
    Off,
    Stderr,
    Stdout,
    File(Arc<LogFile>),
    Service(Arc<Connection>),
}

/// The configuration and what it opened.
struct State {
    config: Config,
    sinks: [Sink; 5],
}

impl State {
    fn sink(&self, source: Source) -> &Sink {
        let [access, aclk, collector, daemon, health] = &self.sinks;
        match source {
            Source::Access => access,
            Source::Aclk => aclk,
            Source::Collector => collector,
            Source::Daemon => daemon,
            Source::Health => health,
        }
    }

    /// Opens the outputs. A file that cannot be opened is replaced by stderr, and reported. A service that is not there is
    /// replaced by stderr too.
    /// `before` is a log that goes to the stderr of the start.
    fn open(
        config: Config,
        program: &str,
        user: Option<u32>,
        before: Option<&LogFile>,
    ) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        let mut failed = Vec::new();
        // the sources share one connection to a service
        let mut connections = Vec::new();
        let sinks = Source::ALL.map(|source| match &config.source(source).output {
            Output::Off => Sink::Off,
            Output::Stderr => Sink::Stderr,
            Output::Stdout => Sink::Stdout,
            Output::File(path) => match LogFile::open(path, user, before) {
                Ok(file) => Sink::File(Arc::new(file)),
                Err(e) => {
                    failed.push(format!("Cannot open log file '{}': {e}.", path.display()));
                    Sink::Stderr
                }
            },
            Output::Service(service) => {
                let known = connections.iter().find(|(known, _)| known == service);
                let connection = match known {
                    Some((_, connection)) => Option::clone(connection),
                    None => {
                        let new = Connection::open(*service, &config, program, &mut errors);
                        let new = new.map(Arc::new);
                        connections.push((*service, new.clone()));
                        new
                    }
                };
                connection.map_or(Sink::Stderr, Sink::Service)
            }
        });
        let state = Self { config, sinks };
        if state.config.settings.redirect_stderr
            && let Sink::File(file) = state.sink(Source::Collector)
            && let Err(e) = system::redirect_stderr(file)
        {
            errors.push(format!("Cannot redirect stderr to the collector log: {e}"));
        }
        // only now stderr is where it stays
        errors.extend(failed.into_iter().map(|why| {
            let stderr = system::name_of_stderr();
            format!("{why} Falling back to stderr, which leads to '{stderr}'.")
        }));
        (state, errors)
    }
}

struct Inner {
    program: String,
    invocation_id: String,
    state: RwLock<Arc<State>>,
    windows: [Mutex<Window>; 5],
    unlimited: AtomicBool,
    /// The highest priority number that any source writes, to skip the rest cheaply.
    most_verbose: AtomicU8,
    stderr: Mutex<StreamState>,
    stdout: Mutex<StreamState>,
    hook: OnceLock<Hook>,
    /// Who the process will run as, while it is root. 0 when it stays root.
    user: AtomicU32,
    /// Until there are writers, the threads that log write.
    queues: OnceLock<Arc<Queues>>,
}

/// The logger of a process. Clones share it.
#[derive(Clone)]
pub struct Logger(Arc<Inner>);

thread_local! {
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static RAW: Cell<bool> = const { Cell::new(false) };
}

/// Refuses to log while the thread is already logging, which formatting a field could try.
struct Busy(&'static LocalKey<Cell<bool>>);

impl Busy {
    fn enter(flag: &'static LocalKey<Cell<bool>>) -> Option<Self> {
        // lazily: a guard that is made and dropped would clear the flag of the one that holds it
        (!flag.replace(true)).then(|| Self(flag))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Reads what decides whether an event is logged, before anything is formatted.
#[derive(Default)]
struct Route {
    source: Option<Source>,
    priority: Option<Priority>,
    fatal: bool,
    /// Not subject to the flood protection, and not counted by it: for the lines of plugins.
    unlimited: bool,
}

impl Visit for Route {
    fn record_str(&mut self, field: &TracingField, value: &str) {
        match field.name() {
            "source" => self.source = Source::from_name(value),
            "priority" => self.priority = Some(Priority::from_name(value)),
            _ => {}
        }
    }

    fn record_bool(&mut self, field: &TracingField, value: bool) {
        match field.name() {
            fatal::MARK => self.fatal = value,
            UNLIMITED => self.unlimited = value,
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &TracingField, value: &dyn std::fmt::Debug) {
        if matches!(field.name(), "source" | "priority") {
            self.record_str(field, &format!("{value:?}"));
        }
    }
}

/// The fields of an event. Of a fatal error, what could be formatted is kept when an argument panics.
fn collect(event: &Event<'_>, fatal: bool) -> Collect {
    let mut fields = Collect::default();
    if !fatal {
        event.record(&mut fields);
    } else if catch_unwind(AssertUnwindSafe(|| event.record(&mut fields))).is_err() {
        fields.message.push_str(" (formatting panicked)");
    }
    fields
}

/// What a span gives to the events under it.
struct SpanContext {
    record: Record,
    source: Option<Source>,
}

extern "C" fn flush_at_exit() {
    crate::flush();
}

impl Logger {
    /// A logger that writes everything to stderr until [`Logger::configure`] is called.
    ///
    /// `program` is the `comm` field; [`crate::invocation_id`] gives the second argument.
    pub fn new(program: &str, invocation_id: Uuid) -> Self {
        let (state, _) = State::open(Config::early(), program, None, None);
        Self(Arc::new(Inner {
            program: program.to_owned(),
            invocation_id: unparse_lower_compact(&invocation_id),
            state: RwLock::new(Arc::new(state)),
            windows: Default::default(),
            unlimited: AtomicBool::new(false),
            most_verbose: AtomicU8::new(Priority::Debug.number()),
            stderr: Mutex::default(),
            stdout: Mutex::default(),
            hook: OnceLock::new(),
            user: AtomicU32::new(0),
            queues: OnceLock::new(),
        }))
    }

    /// Makes this the `tracing` subscriber of the process. To be called once.
    pub fn install(&self) -> Result<(), tracing::subscriber::SetGlobalDefaultError> {
        tracing::subscriber::set_global_default(self.subscriber())
    }

    /// The subscriber that [`Logger::install`] installs, for use in a scope.
    pub fn subscriber(&self) -> impl Subscriber + Send + Sync + use<> {
        tracing_subscriber::registry().with(self.clone())
    }

    /// From now on two threads write the lines, one those of files and one the rest, and a log call waits for no
    /// output. Before, and when this fails, the calling thread writes. To be called once, when the process will not
    /// `fork()` any more: a copy of the process has no writers.
    ///
    /// The first logger with writers is the one that [`crate::flush`] and the end of the process know.
    pub fn start_writers(&self) -> io::Result<()> {
        if self.0.queues.get().is_some() {
            return Ok(());
        }
        let queues = Arc::new(Queues::default());
        for (name, files) in [("LOG[files]", true), ("LOG[others]", false)] {
            let logger = self.clone();
            let queues = queues.clone();
            std::thread::Builder::new()
                .name(name.to_owned())
                .spawn(move || {
                    logger.write_all_of(if files { &queues.files } else { &queues.others })
                })?;
        }
        if OF_PROCESS.set(queues.clone()).is_ok() && !nd_sys::at_exit(flush_at_exit) {
            self.report(vec![
                "The last lines before an exit may be lost.".to_owned(),
            ]);
        }
        // a second call at the same time only made threads that get nothing to do
        let _ = self.0.queues.set(queues);
        Ok(())
    }

    /// Waits until everything logged so far is written, for 5 seconds at most. `false` when it is not.
    pub fn flush(&self) -> bool {
        self.0.queues.get().is_none_or(|q| q.flush())
    }

    /// Adds a finished line, newline included, to the collector log, or to stderr when that is no file: for plugins
    /// that format their own lines. The event log of Windows takes it as the message of an event.
    pub fn collector_line(&self, line: Vec<u8>) {
        let state = self.state();
        match self.0.queues.get() {
            Some(queues) => self.enqueue(queues, &state, Work::Raw(line)),
            None => {
                self.write_raw(&state, &line);
            }
        }
    }

    /// Called with every fatal error, after it is logged. Only the first hook is kept.
    pub fn set_fatal_hook(&self, hook: impl Fn(&Fatal) + Send + Sync + 'static) {
        // a second hook is ignored, as the documentation says
        let _ = self.0.hook.set(Box::new(hook));
    }

    /// Tells a process of root the user that it will run as: a link to a log file may lead to a file of that user. To be
    /// called before [`Logger::configure`], and again with 0 when it stays root after all.
    pub fn will_run_as(&self, uid: u32) {
        self.0.user.store(uid, Ordering::Relaxed);
    }

    /// Applies the `[logs]` settings and reports what is wrong with them in the new logs.
    pub fn configure(&self, settings: &Settings) {
        let (config, mut errors) = Config::parse(settings);
        errors.extend(self.open(config));
        self.report(errors);
    }

    /// Opens every output again, for log rotation (`SIGHUP`). The flood protection does not apply meanwhile.
    ///
    /// Lines that still wait go to the new files. When this returns, nothing is written to the old ones any more,
    /// unless their disk holds a write for longer than 5 seconds.
    pub fn reopen(&self) {
        self.set_flood_protection_enabled(false);
        self.announce("Reopening all log files.");
        let config = self.state().config.clone();
        let errors = self.open(config);
        self.report(errors);
        self.announce("Log files re-opened.");
        self.set_flood_protection_enabled(true);
    }

    /// Off for periods of expected bursts, as at startup and shutdown. The counts start over either way.
    pub fn set_flood_protection_enabled(&self, enabled: bool) {
        self.0.unlimited.store(!enabled, Ordering::Relaxed);
        for window in &self.0.windows {
            *nd_base::lock(window) = Window::default();
        }
    }

    /// The variables that make plugins and scripts log where the daemon logs.
    pub fn child_env(&self) -> Vec<(&'static str, String)> {
        let state = self.state();
        let collector = state.config.source(Source::Collector);
        let connection = match state.sink(Source::Collector) {
            Sink::Service(connection) => Some(connection.as_ref()),
            _ => None,
        };
        let (method, format) = match &collector.output {
            Output::Service(service) => (service.plugin_method(connection), collector.format),
            Output::Stderr => ("stderr", collector.format),
            _ => ("stderr", Format::Logfmt),
        };
        let mut env = vec![
            ("NETDATA_INVOCATION_ID", self.0.invocation_id.clone()),
            ("NETDATA_LOG_METHOD", method.to_owned()),
            ("NETDATA_LOG_FORMAT", format.name().to_owned()),
            ("NETDATA_LOG_LEVEL", collector.level.name().to_owned()),
            (
                "NETDATA_SYSLOG_FACILITY",
                state.config.facility.name().to_owned(),
            ),
            (
                "NETDATA_ERRORS_THROTTLE_PERIOD",
                state.config.flood.period.to_string(),
            ),
            (
                "NETDATA_ERRORS_PER_PERIOD",
                state.config.flood.logs.to_string(),
            ),
        ];
        env.extend(connection.and_then(Connection::variable));
        env
    }

    /// What a child process gets as its stderr: the collector log when it is a file, else the stderr of the daemon.
    pub fn child_stderr(&self) -> io::Result<File> {
        match self.state().sink(Source::Collector) {
            Sink::File(file) => file.file().try_clone(),
            _ => system::copy_of_stderr(),
        }
    }

    /// Gives the log files to the user the daemon is about to become. An output that the process was started with stays
    /// whose it is.
    #[cfg(unix)]
    pub fn chown(&self, owner: Owner) {
        let state = self.state();
        for source in Source::ALL {
            let Sink::File(file) = state.sink(source) else {
                continue;
            };
            if file.is_output_of_process() {
                continue;
            }
            if let Err(e) = nd_files::give(file.file(), owner) {
                self.report(vec![format!(
                    "Cannot change the owner of the {} log: {e}",
                    source.name()
                )]);
            }
        }
    }

    fn state(&self) -> Arc<State> {
        self.0
            .state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn open(&self, config: Config) -> Vec<String> {
        let user = Some(self.0.user.load(Ordering::Relaxed)).filter(|uid| *uid != 0);
        let now = self.state();
        let before = now.sinks.iter().find_map(|sink| match sink {
            Sink::File(file) if file.is_given_stderr() => Some(file.as_ref()),
            _ => None,
        });
        let (state, errors) = State::open(config, &self.0.program, user, before);
        let most_verbose = Source::ALL
            .iter()
            .map(|s| state.config.source(*s).level.number())
            .max()
            .unwrap_or(Priority::Debug.number());
        self.0.most_verbose.store(most_verbose, Ordering::Relaxed);
        *self.0.state.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(state);
        // a writer takes the state anew for every line: only the line in its hands can go to an old output
        if let Some(queues) = self.0.queues.get() {
            queues.pass_current();
        }
        errors
    }

    /// The logger's own messages, which do not depend on it being the subscriber.
    fn own(&self, priority: Priority, message: String) {
        let state = self.state();
        let source = state.config.own_source;
        if priority > state.config.source(source).level {
            return;
        }
        let mut record = self.head(source);
        record.number(Field::Level, priority.number().into());
        self.origin(&mut record);
        record.text(Field::Msg, message);
        let deadline = Instant::now() + STALL;
        self.submit(&state, source, priority, record, deadline);
    }

    fn report(&self, errors: Vec<String>) {
        for error in errors {
            self.own(Priority::Error, error);
        }
    }

    fn announce(&self, message: &str) {
        self.own(Priority::Info, message.to_owned());
    }

    /// The fields every line starts with.
    fn head(&self, source: Source) -> Record {
        let mut record = Record::default();
        record.number(Field::Time, nd_base::now_us());
        record.text(Field::Comm, self.0.program.as_str());
        record.text(Field::Source, source.name());
        record
    }

    /// Who is logging.
    fn origin(&self, record: &mut Record) {
        record.text(Field::InvocationId, self.0.invocation_id.as_str());
        record.number(Field::Tid, nd_sys::thread_id());
        if let Some(name) = std::thread::current().name() {
            record.text(Field::Thread, name);
        }
    }

    /// Gives a line to its writer. Without one it is written here, and waits for an output until `deadline`.
    fn submit(
        &self,
        state: &State,
        source: Source,
        priority: Priority,
        record: Record,
        deadline: Instant,
    ) {
        let Some(queues) = self.0.queues.get() else {
            self.write(state, source, priority, &record, deadline);
            return;
        };
        let record = record.into();
        let work = Work::Line {
            source,
            priority,
            record,
        };
        self.enqueue(queues, state, work);
    }

    fn enqueue(&self, queues: &Queues, state: &State, work: Work) {
        let queue = match state.sink(work.source()) {
            Sink::File(_) => &queues.files,
            _ => &queues.others,
        };
        queue.push(work);
        if fatal::in_progress() {
            queues.flush();
        }
    }

    /// The life of a writer.
    fn write_all_of(&self, queue: &Queue) -> ! {
        loop {
            let work = queue.next();
            let source = work.source();
            // a writer that dies would silence the daemon
            let written = catch_unwind(AssertUnwindSafe(|| self.carry_out(work)));
            if written.unwrap_or(false) {
                self.tell_lost(queue);
            } else {
                queue.lose(source, 1);
            }
            queue.finish();
        }
    }

    fn carry_out(&self, work: Work) -> bool {
        let state = self.state();
        match work {
            Work::Raw(line) => self.write_raw(&state, &line),
            Work::Line {
                source,
                priority,
                record,
            } => {
                let deadline = Instant::now() + STALL;
                self.write(&state, source, priority, &record.into(), deadline)
            }
        }
    }

    /// Says in each log how many of its lines are missing.
    fn tell_lost(&self, queue: &Queue) {
        for (source, lost) in Source::ALL.into_iter().zip(queue.take_lost()) {
            if lost == 0 {
                continue;
            }
            let mut record = self.head(source);
            record.number(Field::Level, Priority::Warning.number().into());
            record.text(Field::InvocationId, self.0.invocation_id.as_str());
            record.text(
                Field::Msg,
                format!(
                    "LOG QUEUE: {lost} lines of this log were lost, because its output was too slow or had no room."
                ),
            );
            let deadline = Instant::now() + STALL;
            if !self.write(&self.state(), source, Priority::Warning, &record, deadline) {
                queue.lose(source, lost);
            }
        }
    }

    /// A finished line of a plugin as the message of a record, which has the level that the line says.
    fn record_of(&self, line: &[u8]) -> (Priority, Record) {
        let line = String::from_utf8_lossy(line.trim_ascii_end());
        let priority = line
            .split(' ')
            .take_while(|word| !word.starts_with("msg="))
            .find_map(|word| word.strip_prefix("level="))
            .map_or(Priority::Warning, Priority::from_name);
        let mut record = self.head(Source::Collector);
        record.number(Field::Level, priority.number().into());
        record.text(Field::InvocationId, self.0.invocation_id.as_str());
        record.text(Field::Msg, line);
        (priority, record)
    }

    fn write_raw(&self, state: &State, line: &[u8]) -> bool {
        let deadline = Instant::now() + STALL;
        match state.sink(Source::Collector) {
            Sink::File(file) => file.write(line, deadline),
            Sink::Service(_) if system::SERVICE_TAKES_LINES => {
                let (priority, record) = self.record_of(line);
                self.write(state, Source::Collector, priority, &record, deadline)
            }
            _ => system::write_stderr(&self.0.stderr, line, deadline),
        }
    }

    /// Waits for an output until `deadline` at the latest, but for a disk without limit. `false` when the line is
    /// lost.
    fn write(
        &self,
        state: &State,
        source: Source,
        priority: Priority,
        record: &Record,
        deadline: Instant,
    ) -> bool {
        let line = |format: Format| {
            let mut line = match format {
                Format::Json => format::json(record),
                Format::Logfmt | Format::Journal => format::logfmt(record),
            };
            line.push(b'\n');
            line
        };
        let format = state.config.source(source).format;
        match state.sink(source) {
            Sink::Off => true,
            Sink::Stderr => system::write_stderr(&self.0.stderr, &line(format), deadline),
            Sink::Stdout => system::write_stdout(&self.0.stdout, &line(format), deadline),
            Sink::File(file) => {
                let line = line(format);
                let written = file.write(&line, deadline);
                // why the daemon ends must be read somewhere, also with a full disk
                if !written && source == Source::Daemon && priority <= Priority::Alert {
                    system::write_given_stderr(&self.0.stderr, &line, deadline);
                }
                written
            }
            Sink::Service(connection) => {
                connection.write(source, priority, record, deadline)
                    || system::write_stderr(&self.0.stderr, &line(format), deadline)
            }
        }
    }

    fn flood_verdict(&self, state: &State, source: Source) -> crate::flood::Verdict {
        let limit = state.config.source(source).flood;
        match (limit, self.0.windows.get(source as usize)) {
            (Some(limit), Some(window)) if !self.0.unlimited.load(Ordering::Relaxed) => {
                nd_base::lock(window).check(limit, &self.0.program, Instant::now())
            }
            _ => crate::flood::Verdict {
                drop: false,
                notice: None,
            },
        }
    }

    /// The record of an event: `context` is what its spans give.
    fn compose(
        &self,
        meta: &Metadata<'_>,
        source: Source,
        priority: Priority,
        context: &Record,
        fields: Collect,
        fatal: bool,
    ) -> Record {
        let mut record = self.head(source);
        record.number(Field::Level, priority.number().into());
        self.origin(&mut record);
        if let Some(line) = meta.line() {
            record.number(Field::CodeLine, line.into());
        }
        record.text(Field::CodeFile, meta.file().unwrap_or_default());
        record.text(Field::CodeFunc, meta.module_path().unwrap_or_default());
        record.merge(context);
        record.merge(&fields.record);

        let mut message = fields.message;
        if !fields.extra.is_empty() {
            if !message.is_empty() {
                message.push(' ');
            }
            message.push_str(&fields.extra);
        }
        if fatal {
            record.text(Field::MsgId, msgid::FATAL);
        }
        record.text(Field::Msg, message);
        record
    }

    /// An event of a thread that is already logging: formatting a field made it, or the panic hook did. Only what
    /// must not be lost is written, straight to stderr, without the spans, the configuration or the lock that
    /// belong to the line being made.
    fn log_raw(&self, event: &Event<'_>) {
        let mut route = Route::default();
        event.record(&mut route);
        if !(route.fatal || std::thread::panicking()) {
            return;
        }
        let Some(_raw) = Busy::enter(&RAW) else {
            return;
        };
        let meta = event.metadata();
        let (source, priority) = if route.fatal {
            (Source::Daemon, Priority::Alert)
        } else {
            (
                route.source.unwrap_or(Source::Daemon),
                route
                    .priority
                    .unwrap_or_else(|| Priority::from_level(meta.level())),
            )
        };
        let fields = collect(event, route.fatal);
        let context = Record::default();
        let record = self.compose(meta, source, priority, &context, fields, route.fatal);
        let mut line = format::logfmt(&record);
        line.push(b'\n');
        let deadline = Instant::now() + STALL;
        system::write_stderr(&Default::default(), &line, deadline);
        if route.fatal {
            fatal::logged();
        }
    }

    /// Writes one event. Returns what the fatal hook needs, when it was one.
    fn log<S>(&self, event: &Event<'_>, ctx: &Context<'_, S>) -> Option<Fatal>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        let meta = event.metadata();
        let mut route = Route::default();
        event.record(&mut route);

        let mut spans = Record::default();
        let mut span_source = None;
        for span in ctx
            .event_scope(event)
            .into_iter()
            .flat_map(|s| s.from_root())
        {
            if let Some(context) = span.extensions().get::<SpanContext>() {
                spans.merge(&context.record);
                span_source = context.source.or(span_source);
            }
        }

        // a fatal error is always logged, to the log of the process
        let source = if route.fatal {
            self.state().config.own_source
        } else {
            route
                .source
                .or(span_source)
                .unwrap_or_else(|| self.state().config.own_source)
        };
        let priority = if route.fatal {
            Priority::Alert
        } else {
            route
                .priority
                .unwrap_or_else(|| Priority::from_level(meta.level()))
        };

        let state = self.state();
        let config = state.config.source(source);
        if !route.fatal && (priority > config.level || matches!(state.sink(source), Sink::Off)) {
            return None;
        }
        let verdict = if route.fatal || route.unlimited {
            crate::flood::Verdict {
                drop: false,
                notice: None,
            }
        } else {
            self.flood_verdict(&state, source)
        };

        let record = (!verdict.drop).then(|| {
            let fields = collect(event, route.fatal);
            self.compose(meta, source, priority, &spans, fields, route.fatal)
        });
        // one for the whole call, however many lines and outputs it takes
        let deadline = Instant::now() + STALL;

        let mut fatal_error = None;
        if let Some(record) = record {
            if route.fatal {
                let errno = match record.get(Field::Errno) {
                    Some(Value::Signed(n)) => format::errno_field(*n),
                    Some(Value::Unsigned(n)) => {
                        i64::try_from(*n).ok().and_then(format::errno_field)
                    }
                    _ => None,
                };
                let message = match record.get(Field::Msg) {
                    Some(Value::Text(t)) => t.clone(),
                    _ => String::new(),
                };
                fatal_error = Some(Fatal {
                    file: meta.file().unwrap_or_default(),
                    line: meta.line().unwrap_or_default(),
                    function: meta.module_path().unwrap_or_default(),
                    message,
                    errno,
                    thread: std::thread::current().name().unwrap_or_default().to_owned(),
                });
            }
            self.submit(&state, source, priority, record, deadline);
            if route.fatal {
                fatal::logged();
            }
        }

        if let Some(notice) = verdict.notice {
            // no level and no thread: it is about the source, not about who was logging
            let mut record = self.head(source);
            record.text(Field::InvocationId, self.0.invocation_id.as_str());
            record.text(Field::MsgId, msgid::FLOOD_PROTECTION);
            record.text(Field::Msg, notice);
            self.submit(&state, source, priority, record, deadline);
        }
        fatal_error
    }
}

impl<S> Layer<S> for Logger
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn register_callsite(&self, meta: &'static Metadata<'static>) -> Interest {
        // spans carry context whatever their level is; events are asked about every time, so that a new
        // configuration needs no rebuild of what `tracing` has cached
        if meta.is_span() {
            Interest::always()
        } else {
            Interest::sometimes()
        }
    }

    fn enabled(&self, meta: &Metadata<'_>, _ctx: Context<'_, S>) -> bool {
        let fields = meta.fields();
        meta.is_span()
            || *meta.level() == tracing::Level::ERROR
            || fields.field("priority").is_some()
            || fields.field(fatal::MARK).is_some()
            || Priority::from_level(meta.level()).number()
                <= self.0.most_verbose.load(Ordering::Relaxed)
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut route = Route::default();
        let mut fields = Collect::default();
        {
            let Some(_busy) = Busy::enter(&BUSY) else {
                return;
            };
            attrs.record(&mut route);
            attrs.record(&mut fields);
        }
        span.extensions_mut().insert(SpanContext {
            record: fields.record,
            source: route.source,
        });
    }

    fn on_record(&self, id: &Id, values: &SpanRecord<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut route = Route::default();
        let mut fields = Collect::default();
        {
            let Some(_busy) = Busy::enter(&BUSY) else {
                return;
            };
            values.record(&mut route);
            values.record(&mut fields);
        }
        if let Some(context) = span.extensions_mut().get_mut::<SpanContext>() {
            context.record.merge(&fields.record);
            context.source = route.source.or(context.source);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let fatal_error = {
            let Some(_busy) = Busy::enter(&BUSY) else {
                self.log_raw(event);
                return;
            };
            self.log(event, &ctx)
        };
        // outside the guard, so that the hook can log
        if let Some(fatal_error) = fatal_error
            && let Some(hook) = self.0.hook.get()
        {
            hook(&fatal_error);
        }
    }
}
