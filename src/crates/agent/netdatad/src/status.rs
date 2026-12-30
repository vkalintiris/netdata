// SPDX-License-Identifier: GPL-3.0-or-later
//! The status file, with what the daemon knows of itself. Every save tells the whole state, so that the next start can
//! say how this run ended, whatever ends it.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use nd_config::Facts;
use nd_config::sections::profile::Profile as ConfigProfile;
use nd_log::fatal;
use nd_status_file::exit::SHUTDOWN_MARKERS;
use nd_status_file::{
    CloudStatus, Crash, CrashRecord, DaemonStatus, DiskSpace, ExitReason, ExitTracker, Fatal,
    Footprint, HardwarePaths, HostId, Identity, Locations, Memory, Metrics, Priority, Profile,
    Recorded, ReportMode, Runtime, Session, SignalCode, SystemInfo as StatusSystemInfo,
};
use nd_system_info::{SystemField, SystemInfo};
use nix::sys::signal::Signal;

use crate::settings::Settings;
use crate::{built, report, sys};

const STACK_TRACES: &str = "std::backtrace (panics and fatal errors)";

pub fn now_ut() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

/// The clock of the wall, in seconds.
pub fn now_s() -> nd_base::Seconds {
    i64::try_from(now_ut() / 1_000_000).unwrap_or(0)
}

/// The seconds of a line such as `/proc/uptime`.
fn boottime() -> i64 {
    nix::time::clock_gettime(nix::time::ClockId::CLOCK_BOOTTIME).map_or(0, |t| t.tv_sec())
}

/// The state that the parts of the daemon report. It is copied into every save.
#[derive(Clone, Default)]
pub struct Moment {
    pub db_mode: &'static str,
    pub db_tiers: u64,
    pub cloud_status: CloudStatus,
    pub claim_id: [u8; 16],
    pub node_id: Option<[u8; 16]>,
    pub system_info: Option<Arc<SystemInfo>>,
    pub timezone: String,
    pub metrics: Metrics,
    /// The memory that dbengine keeps free for others.
    pub oom_protection: u64,
    /// Why the databases may be damaged by the exit, if a writer was abandoned.
    pub sqlite_unsafe: Option<&'static str>,
}

/// What stays the same in a run.
struct Fixed {
    invocation: [u8; 16],
    profile: Profile,
    system_cpus: u64,
    host_id: HostId,
    started_boottime: i64,
    cache_dir: std::path::PathBuf,
    lib_dir: std::path::PathBuf,
    facts: Facts,
}

pub struct StatusFile {
    session: Mutex<Session>,
    moment: RwLock<Moment>,
    pub exit: Arc<ExitTracker>,
    /// The message and the stack trace of the last panic.
    panic: Mutex<Option<(String, String)>>,
    fixed: Fixed,
}

/// A file such as `/proc/sys/kernel/random/boot_id` with a UUID.
fn uuid_in(path: &str) -> [u8; 16] {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| nd_text::uuid::parse(text.trim()))
        .unwrap_or_default()
}

fn machine_id() -> [u8; 16] {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .into_iter()
        .map(uuid_in)
        .find(|id| *id != [0; 16])
        .unwrap_or_default()
}

fn disk_space(dir: &Path) -> Option<DiskSpace> {
    let stat = nix::sys::statvfs::statvfs(dir).ok()?;
    let fragment = stat.fragment_size();
    Some(DiskSpace {
        total: stat.blocks().saturating_mul(fragment),
        free: stat.blocks_available().saturating_mul(fragment),
        inodes_total: stat.files(),
        inodes_free: stat.files_available(),
        read_only: stat.flags().contains(nix::sys::statvfs::FsFlags::ST_RDONLY),
    })
}

/// The most memory this process ever had.
fn own_memory() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .unwrap_or(0)
        .saturating_mul(1024)
}

/// How much the files of the daemon take.
fn footprint(cache: &Path, lib: &Path) -> Footprint {
    let mut sizes = Footprint::default();
    let mut pending = vec![cache.to_path_buf(), lib.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let of_engine = [".ndf", ".njf", ".njfv2"].iter().any(|e| name.ends_with(e));
            let of_sqlite = name.contains(".db") && dir == cache;
            *if of_engine {
                &mut sizes.dbengine
            } else if of_sqlite {
                &mut sizes.sqlite
            } else {
                &mut sizes.other
            } += metadata.len();
        }
    }
    sizes
}

fn for_status(info: &SystemInfo) -> StatusSystemInfo<'_> {
    let get = |field| info.get(field).unwrap_or("");
    StatusSystemInfo {
        architecture: get(SystemField::Architecture),
        virtualization: get(SystemField::Virtualization),
        container: get(SystemField::Container),
        kernel_version: get(SystemField::KernelVersion),
        os_name: get(SystemField::HostOsName),
        os_version: get(SystemField::HostOsVersion),
        os_id: get(SystemField::HostOsId),
        os_id_like: get(SystemField::HostOsIdLike),
        kubernetes: info.get(SystemField::IsK8sNode) == Some("true"),
        cloud_provider: get(SystemField::CloudProviderType),
        cloud_instance: get(SystemField::CloudInstanceType),
        cloud_region: get(SystemField::CloudInstanceRegion),
    }
}

/// The machine GUID and since when it is ours.
pub struct Guid {
    pub uuid: uuid::Uuid,
    pub text: String,
}

impl StatusFile {
    /// Loads what the last run left, then the machine GUID, which that can replace when its own file is damaged.
    /// `user` is who the daemon will run as.
    pub fn open(settings: &Settings, invocation: [u8; 16], user: Option<u32>) -> (Arc<Self>, Guid) {
        let dirs = &settings.directories;
        let identity = Identity {
            version: built::VERSION.to_owned(),
            install_type: nd_system_info::InstallType::read(&dirs.config)
                .install_type
                .unwrap_or_default(),
            sentry_available: false,
            stack_traces: STACK_TRACES.to_owned(),
            boot_id: uuid_in("/proc/sys/kernel/random/boot_id"),
            machine_id: machine_id(),
            hardware: HardwarePaths::new(&settings.host.access_prefix),
        };
        // the identity comes with the first save, which is before any other use of the session
        let nobody = HostId {
            id: [0; 16],
            since_ut: 0,
        };
        let runs_as = user.unwrap_or_else(|| nix::unistd::geteuid().as_raw());
        let session = Session::start(
            Locations::new(&dirs.lib, &dirs.cache, runs_as),
            identity,
            nobody,
        );
        let last = session.last().agent.id;
        let fallback = (!last.is_zero()).then_some(last.0);
        let guid = nd_system_info::machine_guid(&dirs.lib, fallback, user);

        let binary = std::env::current_exe().ok();
        let profile = settings.profile;
        let status = Arc::new(Self {
            session: Mutex::new(session),
            moment: RwLock::new(Moment {
                db_mode: settings.db.mode.name(),
                db_tiers: settings.defaults.storage_tiers as u64,
                ..Moment::default()
            }),
            panic: Mutex::default(),
            exit: Arc::new(ExitTracker::new(binary.as_deref(), &SHUTDOWN_MARKERS)),
            fixed: Fixed {
                invocation,
                profile: Profile {
                    standalone: profile == ConfigProfile::Standalone,
                    parent: profile == ConfigProfile::Parent,
                    child: profile == ConfigProfile::Child,
                    iot: profile == ConfigProfile::Iot,
                },
                system_cpus: settings.facts.system_cpus as u64,
                host_id: HostId {
                    id: guid.uuid,
                    since_ut: guid.last_modified_ut,
                },
                started_boottime: boottime(),
                cache_dir: dirs.cache.clone(),
                lib_dir: dirs.lib.clone(),
                facts: settings.facts.clone(),
            },
        });
        let guid = Guid {
            uuid: uuid::Uuid::from_bytes(guid.uuid),
            text: guid.text,
        };
        (status, guid)
    }

    /// Changes what the next saves tell.
    pub fn tell(&self, change: impl FnOnce(&mut Moment)) {
        change(&mut self.moment.write().unwrap_or_else(PoisonError::into_inner));
    }

    fn with<T>(&self, use_it: impl FnOnce(&mut Session, &Runtime<'_>) -> T) -> T {
        // the values are gathered before the lock is taken: a fatal error may need it at any time
        let moment = self
            .moment
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let fixed = &self.fixed;
        let now = now_ut();
        let boottime = boottime();
        let due = self.lock().footprint_due(now);
        let runtime = Runtime {
            now_ut: now,
            boottime_s: boottime,
            uptime_s: boottime - fixed.started_boottime,
            invocation: fixed.invocation,
            pid: std::process::id(),
            db_mode: moment.db_mode,
            db_tiers: moment.db_tiers,
            cloud_status: moment.cloud_status,
            claim_id: moment.claim_id,
            host_id: fixed.host_id,
            node_id: moment.node_id,
            system_info: moment.system_info.as_deref().map(for_status),
            timezone: &moment.timezone,
            exit_reason: self.exit.get(),
            profile: fixed.profile,
            memory: self.memory().map(|m| Memory {
                total: m.total,
                available: m.available,
                netdata: own_memory(),
                oom_protection: moment.oom_protection,
            }),
            db_disk: disk_space(&fixed.cache_dir),
            system_cpus: fixed.system_cpus,
            metrics: moment.metrics,
            footprint: due.then(|| footprint(&fixed.cache_dir, &fixed.lib_dir)),
            sqlite_unsafe: moment.sqlite_unsafe,
        };
        use_it(&mut self.lock(), &runtime)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn memory(&self) -> Option<nd_config::Memory> {
        nd_config::linux::gather(self.fixed.facts.paths.clone()).memory
    }

    /// The memory that the machine can still give, in bytes.
    pub fn available_memory(&self) -> Option<u64> {
        Some(self.memory()?.available)
    }

    /// The available memory in percent of all.
    pub fn free_memory(&self) -> Option<f64> {
        let memory = self.memory().filter(|m| m.total > 0)?;
        Some(100.0 * memory.available as f64 / memory.total as f64)
    }

    /// Saves, with a new status or the one it has.
    pub fn save(&self, status: Option<DaemonStatus>) {
        self.with(|session, now| session.update(status, now));
    }

    /// `step` as C names it, without the `startup()` around it.
    pub fn startup_step(&self, step: &str) {
        self.with(|session, now| session.startup_step(Some(&format!("startup({step})")), now));
    }

    /// The daemon is ready.
    pub fn running(&self) {
        self.with(|session, now| {
            session.startup_step(None, now);
            session.update(Some(DaemonStatus::Running), now);
        });
    }

    pub fn shutdown_step(&self, step: Option<&str>, timings: &str) {
        self.with(|session, now| session.shutdown_step(step, timings, now));
    }

    /// The shutdown hangs in `step`: the last thing the watcher records.
    pub fn shutdown_timeout(&self, step: &str, timings: &str) {
        let reason = self
            .moment
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .sqlite_unsafe;
        self.lock().shutdown_timeout(step, timings, reason);
    }

    pub fn gave_up(&self, services: &str) {
        self.lock().shutdown_gave_up(services, "");
    }

    pub fn exited(&self, took: Duration) {
        let took = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        self.with(|session, now| {
            session.shutdown_step(None, "", now);
            session.set_shutdown_duration(took);
            session.update(Some(DaemonStatus::Exited), now);
        });
    }

    /// Adds the hardware, which the status file knows, to the system information.
    pub fn describe_hardware(&self, info: &mut SystemInfo) {
        let session = self.lock();
        let product = &session.status().product;
        info.set_hardware(
            Some(&product.id),
            Some(&product.name),
            Some(&product.vendor),
            Some(&product.kind),
        );
    }

    /// How long the last shutdown took, if it is known.
    pub fn last_shutdown_ut(&self) -> Option<i64> {
        let duration = self.lock().last_shutdown_duration_ut();
        i64::try_from(duration).ok().filter(|d| *d > 0)
    }

    /// Logs how the last run ended and reports it, when `[global] crash reports` allows it.
    pub fn check_last_exit(&self, settings: &Settings, url: &str) {
        self.startup_step("crash reports check");
        let (last, default) = {
            let mut session = self.lock();
            let last = session.check_last_exit();
            let default = nd_status_file::default_reports_enabled(
                settings.telemetry(),
                session.status(),
                session.last(),
            );
            (last, default)
        };
        let log = &last.log;
        let msg_id = nd_log::msgid::STARTUP;
        match last.exit.log_priority {
            Priority::Critical | Priority::Error => {
                tracing::error!(msg_id = %msg_id, "{log}");
            }
            Priority::Warning => tracing::warn!(msg_id = %msg_id, "{log}"),
            _ => tracing::info!(msg_id = %msg_id, priority = "notice", "{log}"),
        }

        let setting = settings.config.get(
            "global",
            "crash reports",
            if default { "all" } else { "off" },
        );
        let mode = ReportMode::parse(&setting, default);
        let Some(report) = self.lock().report(
            &last,
            mode,
            report::under_ci(|name| std::env::var_os(name).is_some()),
            std::process::id(),
            now_ut(),
        ) else {
            return;
        };
        self.startup_step("crash reports curl");
        if report::send(url, &report.body) {
            self.lock().posted(&report, now_ut());
            tracing::info!("Posted last status to agent-events successfully.");
        } else {
            tracing::info!("Failed to post last status to agent-events.");
        }
    }

    /// Makes deadly signals leave a record.
    pub fn watch_signals(&self) {
        let writer = self.lock().crash_writer();
        let exit = self.exit.clone();
        let installed = sys::install_crash_handlers(move |signal| {
            let reason = reason_of(signal.signal);
            exit.add(reason);
            let recorded = writer.record(&Crash {
                reason,
                signal: Some(SignalCode {
                    signo: signal.signal,
                    code: signal.code,
                }),
                fault_address: signal.address,
                thread_id: signal.thread_id,
                thread_name: signal.thread_name,
                worker_job_id: 0,
                will_capture_stack_trace: false,
            });
            // a stack trace would need far more stack than a handler has: the record goes without
            if let Recorded::Saved(record) = recorded {
                drop::<CrashRecord<'_>>(record);
            }
        });
        if let Err(e) = installed {
            fatal!("Cannot install the handlers of deadly signals: {e}");
        }
    }

    /// Keeps a panic for the fatal error that may follow.
    pub fn panicked(&self, message: String, trace: String) {
        *self.panic.lock().unwrap_or_else(PoisonError::into_inner) = Some((message, trace));
    }

    /// Records a fatal error.
    pub fn record_fatal(&self, fatal: &nd_log::Fatal) {
        self.exit.add(ExitReason::FATAL);
        let panic = self
            .panic
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            // others were caught where they happened
            .filter(|_| fatal.message.ends_with("panicked"));
        let (message, trace) = match panic {
            Some((panic, trace)) => (format!("{}: {panic}", fatal.message), trace),
            None => (
                fatal.message.clone(),
                std::backtrace::Backtrace::force_capture().to_string(),
            ),
        };
        let mut session = self.lock();
        session.fatal(&Fatal {
            filename: fatal.file,
            function: fatal.function,
            message: &message,
            errno: fatal.errno.as_deref().unwrap_or(""),
            line: fatal.line.into(),
            thread_id: sys::thread_id(),
            thread_name: &fatal.thread,
            worker_job_id: 0,
        });
        session.stack_trace(&trace, root_function(&trace));
        // the next start tells a failed start and a failed shutdown from an error in between
        let running = session.status().agent.status == DaemonStatus::Running;
        drop(session);
        self.save(running.then_some(DaemonStatus::Exited));
    }
}

/// The first function of ours in a stack trace, below those that only report the error.
fn root_function(trace: &str) -> &str {
    const REPORTERS: [&str; 5] = [
        "nd_log::",
        "tracing",
        "record_fatal",
        "netdatad::start::log_panics",
        "netdatad::start::prepare::{{closure}}",
    ];
    trace
        .lines()
        .filter_map(|line| Some(line.trim().split_once(": ")?.1))
        .find(|name| {
            (name.starts_with("nd_") || name.starts_with("netdata"))
                && !REPORTERS.iter().any(|r| name.contains(r))
        })
        .unwrap_or("")
}

fn reason_of(signal: i32) -> ExitReason {
    match Signal::try_from(signal) {
        Ok(Signal::SIGBUS) => ExitReason::SIGBUS,
        Ok(Signal::SIGFPE) => ExitReason::SIGFPE,
        Ok(Signal::SIGILL) => ExitReason::SIGILL,
        Ok(Signal::SIGABRT) => ExitReason::SIGABRT,
        Ok(Signal::SIGSYS) => ExitReason::SIGSYS,
        Ok(Signal::SIGXCPU) => ExitReason::SIGXCPU,
        Ok(Signal::SIGXFSZ) => ExitReason::SIGXFSZ,
        _ => ExitReason::SIGSEGV,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use nd_config::{Config, NetdataConf};

    use super::*;

    /// The status file of a daemon with its directories below `dir`.
    pub(crate) fn status_in(dir: &Path) -> Arc<StatusFile> {
        let config = Config::new();
        for name in ["config", "stock config", "cache", "lib", "log", "web"] {
            let path = dir.join(name);
            std::fs::create_dir_all(&path).unwrap();
            config.set("directories", name, &path.to_string_lossy());
        }
        let config = Arc::new(config);
        let facts = nd_config::linux::gather(built::paths());
        let startup = NetdataConf::load(&config, &facts, None, false);
        StatusFile::open(
            &Settings::load(config, Arc::default(), facts, startup),
            [1; 16],
            None,
        )
        .0
    }

    #[test]
    fn the_root_function_is_ours() {
        let trace = "   0: std::backtrace::Backtrace::create\n   1: netdatad::status::StatusFile::record_fatal\n\
                     \x20            at ./src/status.rs:1:1\n   2: nd_log::fatal::begin\n   3: nd_sqlite::open::open_meta\n\
                     \x20  4: netdatad::daemon::run\n";
        assert_eq!(root_function(trace), "nd_sqlite::open::open_meta");
        assert_eq!(root_function("nothing"), "");
    }

    #[test]
    fn a_fatal_error_tells_the_panic_that_led_to_it() {
        for (message, expected) in [
            ("'part' panicked", "'part' panicked: boom"),
            ("no space", "no space"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let status = status_in(dir.path());
            status.running();
            status.panicked("boom".to_owned(), "0: netdatad::x".to_owned());
            status.record_fatal(&nd_log::Fatal {
                file: "x.rs",
                line: 1,
                function: "x",
                message: message.to_owned(),
                errno: None,
                thread: "WORKER".to_owned(),
            });
            let text = std::fs::read_to_string(dir.path().join("lib/status-netdata.json")).unwrap();
            let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(saved["fatal"]["message"], expected);
            assert_eq!(saved["agent"]["status"], "exited");
        }
    }

    #[test]
    fn files_are_counted_by_what_they_belong_to() {
        let cache = tempfile::tempdir().unwrap();
        let lib = tempfile::tempdir().unwrap();
        std::fs::create_dir(cache.path().join("dbengine")).unwrap();
        std::fs::write(cache.path().join("dbengine/datafile-1-1.ndf"), "12345").unwrap();
        std::fs::write(cache.path().join("netdata-meta.db"), "123").unwrap();
        std::fs::write(lib.path().join("other"), "1").unwrap();
        let sizes = footprint(cache.path(), lib.path());
        assert_eq!((sizes.dbengine, sizes.sqlite, sizes.other), (5, 3, 1));
    }
}
