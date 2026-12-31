// SPDX-License-Identifier: GPL-3.0-or-later
//! The status of this run, from startup to exit.

use std::sync::Arc;

use nd_sys::Hardware;

use crate::classify::{Exit, classify, same_boot};
use crate::crash::{CrashWriter, INFO_PREFIX, NO_BACKEND, WILL_CAPTURE, trace_is_empty};
use crate::exit::ExitReason;
use crate::hardware::Dmi;
use crate::product::product_name_vendor_type;
use crate::report::{Report, ReportMode, Reported, build};
use crate::status::{
    CloudStatus, DaemonStatus, DiskSpace, Fault, Footprint, HostId, Id, Memory, Metrics, Profile,
    SHORT_MAX, Status, TRACE_MAX, Timestamp, VERSION, cut,
};
use crate::store::{Locations, PROGRESS_FILENAME, STATUS_FILENAME};
use crate::trace;

/// The header of the step timings that the shutdown watcher keeps in the stack trace.
const TIMINGS_HEADER: &str = "info:  shutdown steps timings";
const FOOTPRINT_EVERY_UT: u64 = 600 * 1_000_000;

const MESSAGE_MAX: usize = 511;
const ABANDONED_MAX: usize = 639;

/// What does not change while the daemon runs.
#[derive(Clone, Debug)]
pub struct Identity {
    pub version: String,
    pub install_type: String,
    pub sentry_available: bool,
    /// The name of the stack trace backend, empty when there is none.
    pub stack_traces: String,
    pub boot_id: [u8; 16],
    pub machine_id: [u8; 16],
    pub hardware: Hardware,
}

/// The system information of localhost, once it is detected. Empty fields leave the status as it is, and so do
/// cloud fields that are `unknown`.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemInfo<'a> {
    pub architecture: &'a str,
    pub virtualization: &'a str,
    pub container: &'a str,
    pub kernel_version: &'a str,
    pub os_name: &'a str,
    pub os_version: &'a str,
    pub os_id: &'a str,
    pub os_id_like: &'a str,
    pub kubernetes: bool,
    pub cloud_provider: &'a str,
    pub cloud_instance: &'a str,
    pub cloud_region: &'a str,
}

/// The values of the moment, for [`Session::update`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Runtime<'a> {
    pub now_ut: u64,
    /// Seconds since the system booted.
    pub boottime_s: i64,
    /// Seconds since the daemon started.
    pub uptime_s: i64,
    pub invocation: [u8; 16],
    pub pid: u32,
    pub db_mode: &'a str,
    pub db_tiers: u64,
    pub cloud_status: CloudStatus,
    pub claim_id: [u8; 16],
    pub host_id: HostId,
    pub node_id: Option<[u8; 16]>,
    pub system_info: Option<SystemInfo<'a>>,
    pub timezone: &'a str,
    pub exit_reason: ExitReason,
    pub profile: Profile,
    /// `None` when memory or disk space could not be read.
    pub memory: Option<Memory>,
    pub db_disk: Option<DiskSpace>,
    pub system_cpus: u64,
    pub metrics: Metrics,
    /// Measure it when [`Session::footprint_due`] says so; the time is set here.
    pub footprint: Option<Footprint>,
    /// Why the SQLite teardown is unsafe, read while exiting.
    pub sqlite_unsafe: Option<&'a str>,
}

/// A fatal error. Empty fields leave the status as it is.
#[derive(Clone, Copy, Debug, Default)]
pub struct Fatal<'a> {
    pub filename: &'a str,
    pub function: &'a str,
    pub message: &'a str,
    pub errno: &'a str,
    pub line: u64,
    pub thread_id: u64,
    pub thread_name: &'a str,
    pub worker_job_id: u64,
}

/// How the last run ended, and what to log about it.
#[derive(Clone, Debug)]
pub struct LastExit {
    pub exit: Exit,
    /// The startup log entry, with priority [`Exit::log_priority`] and the message id of a start.
    pub log: String,
}

fn set(field: &mut String, value: &str, max: usize) {
    if !value.is_empty() {
        cut(value, max).clone_into(field);
    }
}

/// The status of this run. One per daemon; share it behind a mutex.
pub struct Session {
    locations: Locations,
    crash: Arc<CrashWriter>,
    identity: Identity,
    current: Status,
    last: Status,
    init_started_ut: u64,
    exit_started_ut: u64,
    footprint_ut: u64,
    system_info_read: bool,
    stale_copies_removed: bool,
    fatal_seen: bool,
    timed_out: bool,
    /// The exit reasons found here, which the caller's may not have.
    reasons: ExitReason,
}

impl Session {
    /// Loads the last status and builds the one of this run from it. Nothing is saved yet.
    pub fn start(locations: Locations, identity: Identity, host_id: HostId) -> Session {
        let load = |name| locations.read_newest(name).and_then(|t| Status::parse(&t));
        let mut last = load(STATUS_FILENAME);
        // The progress record only refines a loaded status of the same run: deleting the status file, to reset the
        // identity of a VM template, must not bring the previous run back. A status file that already holds the end
        // of the run, or a crash, has precedence.
        if let Some(status) = &last
            && let Some(progress) = load(PROGRESS_FILENAME)
            && !progress.agent.ephemeral_id.is_zero()
            && progress.agent.ephemeral_id == status.agent.ephemeral_id
            && status.agent.status != DaemonStatus::Exited
            && !status.agent.exit_reason.intersects(ExitReason::ABNORMAL)
        {
            last = Some(progress);
        }
        locations.remove(PROGRESS_FILENAME);

        let last = last.unwrap_or_default();
        let current = next_run(&last, &identity, host_id);
        let crash = Arc::new(CrashWriter::new(&locations));
        crash.publish(&current);
        Session {
            locations,
            crash,
            identity,
            current,
            last,
            init_started_ut: 0,
            exit_started_ut: 0,
            footprint_ut: 0,
            system_info_read: false,
            stale_copies_removed: false,
            fatal_seen: false,
            timed_out: false,
            reasons: ExitReason::NONE,
        }
    }

    /// The handle for signal handlers.
    pub fn crash_writer(&self) -> Arc<CrashWriter> {
        self.crash.clone()
    }

    /// The status of this run.
    pub fn status(&self) -> &Status {
        &self.current
    }

    /// The status of the last run.
    pub fn last(&self) -> &Status {
        &self.last
    }

    fn save_as(&mut self, filename: &str, sync: bool) -> bool {
        // the crash record must not be overwritten while the process dies
        if self.crash.has_crashed() {
            return false;
        }
        self.crash.publish(&self.current);
        let Ok(text) = serde_json::to_vec_pretty(&self.current) else {
            return false;
        };
        let Some(dir) = self
            .locations
            .save(filename, &text, sync, Some(&self.crash))
        else {
            return false;
        };
        if filename == STATUS_FILENAME {
            // older copies elsewhere must not be taken for newer ones
            if dir == self.locations.primary && !self.stale_copies_removed {
                self.stale_copies_removed = true;
                // the crash record may be one of them
                self.crash
                    .unless_crashed(|| self.locations.remove_fallbacks(filename));
            }
        }
        true
    }

    fn save(&mut self) -> bool {
        self.save_as(STATUS_FILENAME, true)
    }

    /// Whether [`Runtime::footprint`] should be measured for the next update.
    pub fn footprint_due(&self, now_ut: u64) -> bool {
        self.footprint_ut == 0 || now_ut.saturating_sub(self.footprint_ut) >= FOOTPRINT_EVERY_UT
    }

    fn refresh(&mut self, status: Option<DaemonStatus>, now: &Runtime<'_>) {
        let due = self.footprint_due(now.now_ut);
        let seconds = |from: u64| (now.now_ut.saturating_sub(from) + 500_000) as i64 / 1_000_000;
        if self.init_started_ut == 0 {
            self.init_started_ut = now.now_ut;
        }
        let ds = &mut self.current;
        // the durations count up to the save that leaves the state
        if ds.agent.status == DaemonStatus::Initializing {
            ds.agent.timings.init = seconds(self.init_started_ut);
        }
        if ds.agent.status == DaemonStatus::Exiting {
            ds.agent.timings.exit = seconds(self.exit_started_ut);
        }

        ds.timestamp = Timestamp(now.now_ut);
        std::env::consts::OS.clone_into(&mut ds.os.kind);
        ds.agent.id = Id(now.host_id.id);
        ds.agent.since = Timestamp(now.host_id.since_ut);
        ds.host.uptime = now.boottime_s;
        ds.agent.uptime = now.uptime_s;
        ds.agent.ephemeral_id = Id(now.invocation);
        set(&mut ds.agent.db_mode, now.db_mode, SHORT_MAX);
        ds.agent.db_tiers = now.db_tiers;
        ds.agent.pid = now.pid.into();
        ds.agent.aclk.update(now.cloud_status);
        ds.agent.claim_id = Id(now.claim_id);
        if let Some(id) = now.node_id.filter(|id| *id != [0; 16]) {
            ds.agent.node_id = Id(id);
        }
        if let Some(info) = &now.system_info
            && !self.system_info_read
        {
            apply_system_info(ds, info);
            product_name_vendor_type(ds, &self.identity.hardware);
            self.system_info_read = true;
        }
        set(&mut ds.host.timezone, now.timezone, SHORT_MAX);
        ds.agent.exit_reason = now.exit_reason | self.reasons;
        ds.agent.profile = now.profile;
        if let Some(status) = status {
            ds.agent.status = status;
        }
        // the peak memory of the daemon survives a failed reading
        let peak = ds.host.memory.value.map_or(0, |m| m.netdata);
        ds.host.memory.value = now.memory.map(|m| Memory {
            netdata: m.netdata.max(peak),
            ..m
        });
        ds.host.disk.db.value = now.db_disk;
        ds.host.system_cpus = now.system_cpus;
        ds.metrics = now.metrics;
        if let Some(footprint) = now.footprint
            && due
        {
            self.footprint_ut = now.now_ut;
            ds.host.disk.netdata = Footprint {
                last_updated: Timestamp(now.now_ut),
                ..footprint
            };
        }
        if matches!(status, Some(DaemonStatus::Exiting | DaemonStatus::Exited)) {
            keep_sqlite_reason(ds, now.sqlite_unsafe);
        }
    }

    /// Takes the values of the moment and saves. `None` keeps the status. The first `Exiting` save is synced to the
    /// status file; the later ones are progress records.
    pub fn update(&mut self, status: Option<DaemonStatus>, now: &Runtime<'_>) -> bool {
        let exit_starts = status == Some(DaemonStatus::Exiting) && self.exit_started_ut == 0;
        if exit_starts {
            self.exit_started_ut = now.now_ut;
        }
        self.refresh(status, now);
        if status == Some(DaemonStatus::Exiting) && !exit_starts {
            self.save_as(PROGRESS_FILENAME, false)
        } else {
            self.save()
        }
    }

    /// Records the step of the startup; `None` clears it. Ignored after a fatal error.
    pub fn startup_step(&mut self, step: Option<&str>, now: &Runtime<'_>) {
        if !self.current.fatal.filename.is_empty() {
            return;
        }
        cut(step.unwrap_or_default(), SHORT_MAX).clone_into(&mut self.current.fatal.function);
        self.update(Some(DaemonStatus::Initializing), now);
    }

    /// Records the step of the shutdown and its timings. Ignored after a fatal error or the shutdown timeout.
    pub fn shutdown_step(&mut self, step: Option<&str>, timings: &str, now: &Runtime<'_>) {
        if !self.current.fatal.filename.is_empty() || self.timed_out {
            return;
        }
        let function = step.map(|s| format!("shutdown({s})")).unwrap_or_default();
        cut(&function, SHORT_MAX).clone_into(&mut self.current.fatal.function);
        if trace_is_empty(&self.current) {
            set(&mut self.current.fatal.stack_trace, timings, TRACE_MAX);
        }
        self.update(Some(DaemonStatus::Exiting), now);
    }

    fn add_reason(&mut self, reason: ExitReason) {
        self.reasons |= reason;
        self.current.agent.exit_reason |= reason;
    }

    /// The fatal log hook. Only the first one is recorded; it returns `false` for the others. It saves without a
    /// stack trace, to be sure to have the event: capture one next and give it to [`Session::stack_trace`].
    pub fn fatal(&mut self, fatal: &Fatal<'_>) -> bool {
        if std::mem::replace(&mut self.fatal_seen, true) {
            return false;
        }
        self.add_reason(ExitReason::FATAL);
        let f = &mut self.current.fatal;
        if f.thread_id == 0 {
            f.thread_id = fatal.thread_id;
        }
        if f.thread.is_empty() {
            set(&mut f.thread, fatal.thread_name, SHORT_MAX);
        }
        set(&mut f.filename, fatal.filename, SHORT_MAX);
        set(&mut f.function, fatal.function, SHORT_MAX);
        set(&mut f.message, fatal.message, MESSAGE_MAX);
        set(&mut f.errno, fatal.errno, SHORT_MAX);
        if f.worker_job_id == 0 {
            f.worker_job_id = fatal.worker_job_id;
        }
        if fatal.line != 0 {
            f.line = fatal.line;
        }
        let note = if self.current.agent.stack_traces.is_empty() {
            NO_BACKEND
        } else {
            WILL_CAPTURE
        };
        if trace_is_empty(&self.current) {
            note.clone_into(&mut self.current.fatal.stack_trace);
        }
        self.save();
        true
    }

    /// The stack trace of a fatal error.
    pub fn stack_trace(&mut self, trace: &str, root_function: &str) {
        let f = &mut self.current.fatal;
        if f.function.is_empty() || f.function.starts_with("thread:") {
            set(&mut f.function, root_function, SHORT_MAX);
        }
        if !trace.is_empty() {
            set(&mut f.stack_trace, trace, TRACE_MAX);
            self.save();
        }
    }

    /// The shutdown watchdog fired. Later shutdown steps are ignored.
    pub fn shutdown_timeout(&mut self, step: &str, timings: &str, sqlite_unsafe: Option<&str>) {
        if std::mem::replace(&mut self.timed_out, true) {
            return;
        }
        self.add_reason(ExitReason::SHUTDOWN_TIMEOUT);
        if !timings.is_empty() && trace_is_empty(&self.current) {
            let trace = if let Some(rest) = timings.strip_prefix(TIMINGS_HEADER) {
                format!("shutdown timings:{rest}")
            } else if let Some(rest) = timings.strip_prefix(INFO_PREFIX) {
                format!("shutdown timings: {rest}")
            } else {
                timings.to_owned()
            };
            set(&mut self.current.fatal.stack_trace, &trace, TRACE_MAX);
        }
        let f = &mut self.current.fatal;
        if !step.is_empty() && f.message.is_empty() {
            let message = format!("shutdown timed out at step: {step}");
            set(&mut f.message, &message, MESSAGE_MAX);
        }
        "shutdown_timeout".clone_into(&mut f.function);
        keep_sqlite_reason(&mut self.current, sqlite_unsafe);
        self.save();
    }

    /// A bounded wait of the shutdown gave up on services and threads. Saved with the next save.
    pub fn shutdown_gave_up(&mut self, services: &str, threads: &str) {
        // each entry is capped, so that an early one cannot crowd out the later ones; cuts are marked
        let full = format!("[ {services}] {threads}");
        let entry = if full.len() > 159 {
            format!("{}...", cut(&full, 156))
        } else {
            full
        };
        let list = &mut self.current.agent.shutdown.abandoned;
        if list.len() + 2 + entry.len() <= ABANDONED_MAX - 3 {
            if !list.is_empty() {
                list.push_str("; ");
            }
            list.push_str(&entry);
        } else if !list.ends_with("...") {
            list.push_str("...");
        }
    }

    /// The duration of a completed shutdown; save it with the `Exited` update.
    pub fn set_shutdown_duration(&mut self, duration_ut: u64) {
        self.current.agent.timings.exit_ut = duration_ut;
    }

    /// The duration of the last shutdown, or zero when it did not complete.
    pub fn last_shutdown_duration_ut(&self) -> u64 {
        if self.last.agent.status != DaemonStatus::Exited || self.last.has_crashed() {
            return 0;
        }
        self.last.agent.timings.exit_ut
    }

    pub fn was_incomplete_shutdown(&self) -> bool {
        self.last.agent.status == DaemonStatus::Exiting
    }

    /// Classifies the last exit.
    pub fn check_last_exit(&mut self) -> LastExit {
        name_the_trace(&mut self.last.fatal);
        let exit = classify(&mut self.last, &self.current);
        let mut log = format!(
            "Netdata Agent version '{}' is starting...\nLast exit status: {} ({}):\n\n",
            self.identity.version, exit.message, exit.cause
        );
        if self.last.agent.status != DaemonStatus::None {
            log.push_str(&self.last.to_string());
        }
        LastExit { exit, log }
    }

    /// The report to post, if this exit is to be reported and was not already. `under_ci` suppresses the reports of
    /// the first runs of a test machine.
    pub fn report(
        &mut self,
        last: &LastExit,
        mode: ReportMode,
        under_ci: bool,
        pid: u32,
        now_ut: u64,
    ) -> Option<Report> {
        let exit = &last.exit;
        let no_previous = self.last.agent.status == DaemonStatus::None;
        let wanted = mode == ReportMode::All || (exit.crash && mode == ReportMode::Crashes);
        if !wanted || (self.last.agent.restarts <= 1 && under_ci) {
            return None;
        }
        // a new install that cannot save its status would report itself at every start
        if no_previous && !self.save() {
            return None;
        }
        // with nothing to tell about the last run, the report describes this one
        let fresh;
        let status = if no_previous {
            let mut status = self.current.clone();
            status.agent.status = DaemonStatus::None;
            status.agent.exit_reason = ExitReason::NONE;
            status.fatal = Default::default();
            fresh = status;
            &fresh
        } else {
            &self.last
        };
        let report = build(status, exit, &self.identity.version, pid)?;
        (!Reported::load(&self.locations).contains(&report, now_ut)).then_some(report)
    }

    /// Counts and remembers a report that was delivered. Send it without holding the session: it may take
    /// [`crate::POST_TIMEOUT`].
    pub fn posted(&mut self, report: &Report, now_ut: u64) {
        self.current.agent.posts += 1;
        Reported::load(&self.locations).add(report, now_ut, &self.locations);
        self.save();
    }
}

/// A signal handler left addresses: the names come now, before the trace is logged, compared and reported.
fn name_the_trace(fatal: &mut Fault) {
    let Some(named) = trace::resolve(&fatal.stack_trace) else {
        return;
    };
    if fatal.function.is_empty() || fatal.function.starts_with("thread:") {
        let root = trace::root_function(&named);
        if !root.is_empty() {
            set(&mut fatal.function, root, SHORT_MAX);
        }
    }
    fatal.stack_trace = named;
}

fn keep_sqlite_reason(ds: &mut Status, reason: Option<&str>) {
    if let Some(reason) = reason
        && ds.agent.shutdown.sqlite_unsafe.is_empty()
    {
        set(&mut ds.agent.shutdown.sqlite_unsafe, reason, SHORT_MAX);
    }
}

fn apply_system_info(ds: &mut Status, info: &SystemInfo<'_>) {
    let cloud = |v: &'_ str| {
        if v.eq_ignore_ascii_case("unknown") {
            ""
        } else {
            v
        }
        .to_owned()
    };
    set(&mut ds.host.architecture, info.architecture, SHORT_MAX);
    set(&mut ds.host.virtualization, info.virtualization, SHORT_MAX);
    set(&mut ds.host.container, info.container, SHORT_MAX);
    set(&mut ds.os.kernel, info.kernel_version, SHORT_MAX);
    set(&mut ds.os.name, info.os_name, SHORT_MAX);
    set(&mut ds.os.version, info.os_version, SHORT_MAX);
    set(&mut ds.os.family, info.os_id, SHORT_MAX);
    set(&mut ds.os.platform, info.os_id_like, SHORT_MAX);
    ds.agent.kubernetes = info.kubernetes;
    set(
        &mut ds.host.cloud_provider,
        &cloud(info.cloud_provider),
        SHORT_MAX,
    );
    set(
        &mut ds.host.cloud_instance,
        &cloud(info.cloud_instance),
        SHORT_MAX,
    );
    set(
        &mut ds.host.cloud_region,
        &cloud(info.cloud_region),
        SHORT_MAX,
    );
}

/// The status a new run starts with: what identifies the machine and the agent is carried over, and the run that
/// ended is counted.
fn next_run(last: &Status, identity: &Identity, host_id: HostId) -> Status {
    let previous = &last.agent;
    let mut ds = Status {
        version: VERSION,
        os: last.os.clone(),
        ..Status::default()
    };
    ds.agent.id = Id(host_id.id);
    ds.agent.since = Timestamp(host_id.since_ut);
    "none".clone_into(&mut ds.agent.db_mode);
    ds.agent.version.clone_from(&identity.version);
    ds.agent.install_type.clone_from(&identity.install_type);
    ds.agent.stack_traces.clone_from(&identity.stack_traces);
    ds.agent.sentry_available = identity.sentry_available;
    ds.agent.claim_id = previous.claim_id;
    ds.agent.node_id = previous.node_id;
    ds.agent.posts = previous.posts;
    ds.agent.restarts = previous.restarts.saturating_add(1);
    ds.agent.crashes = previous.crashes;
    ds.agent.reliability = if last.has_crashed() && previous.status != DaemonStatus::None {
        ds.agent.crashes = ds.agent.crashes.saturating_add(1);
        previous.reliability.min(0).saturating_sub(1)
    } else {
        previous.reliability.max(0).saturating_add(1)
    };

    let host = &last.host;
    ds.host.id = Id(identity.machine_id);
    ds.host.architecture.clone_from(&host.architecture);
    ds.host.virtualization.clone_from(&host.virtualization);
    ds.host.container.clone_from(&host.container);
    ds.host.timezone.clone_from(&host.timezone);
    ds.host.cloud_provider.clone_from(&host.cloud_provider);
    ds.host.cloud_instance.clone_from(&host.cloud_instance);
    ds.host.cloud_region.clone_from(&host.cloud_region);
    // the same boot, with a boot time that drifted
    ds.host.boot.id = if same_boot(identity.boot_id, host.boot.id.0) {
        host.boot.id
    } else {
        Id(identity.boot_id)
    };

    ds.hw = Dmi::read(&identity.hardware);
    product_name_vendor_type(&mut ds, &identity.hardware);
    ds
}
