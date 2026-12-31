// SPDX-License-Identifier: GPL-3.0-or-later
//! One collection: what was read since the last one, which JVMs are asked for next, and the charts
//! and table rows that follow.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::charts::{COVERAGE, ChartDef, DISCOVERY, FAILURES, OMISSIONS, READER};
use crate::history::{Admission, Candidate, Histories, MAX_HISTORIES, SIGHTINGS};
use crate::identity::role;
use crate::launch::{LaunchName, launch_name};
use crate::perfdata::{Policy, Reading, Signal};
use crate::pool::{Failures, Finished, Miss, Pool, ReaderState};
use crate::procfs;
use crate::program::ReaderProgram;
use crate::report::{Chart, Process, Report};
use crate::source::Owner;
use crate::table::{Progress, Row, Snapshot, Table};

/// How long the host's charts stay after the last JVM: a restart is shorter.
const IDLE_GRACE: Duration = Duration::from_secs(30);

/// `setting` is `NETDATA_APPS_JVM`, which Netdata sets from `[plugin:apps] jvm`. A host prefix
/// means the files of another system, which this cannot reach.
pub fn enabled_by(setting: Option<&str>, host_prefix: &str) -> bool {
    setting == Some("yes") && host_prefix.is_empty()
}

#[derive(Clone, Debug)]
pub struct Options {
    /// The time between two collections.
    pub interval: Duration,
    /// `/proc`.
    pub proc_root: PathBuf,
    pub reader: ReaderProgram,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The reader must run as an ordinary user, and there is none to run it as.
    Root,
    /// The kernel cannot filter system calls the way the reader needs.
    Kernel,
    /// There is no system call filter for this processor.
    Processor,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StartError::Root => "the real user or group is root",
            StartError::Kernel => "the kernel has no seccomp action to kill a process",
            StartError::Processor => "no system call filter for this processor",
        })
    }
}

impl std::error::Error for StartError {}

/// The time since boot, including time asleep.
fn since_boot() -> Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    Duration::new(
        u64::try_from(now.tv_sec).unwrap_or(0),
        u32::try_from(now.tv_nsec).unwrap_or(0),
    )
}

pub(crate) fn wall_ms() -> u64 {
    epoch_ms(SystemTime::now())
}

/// The latest result of one JVM.
struct Latest {
    outcome: Result<Reading, Miss>,
    /// Time since boot and wall clock of the reading.
    at: Duration,
    wall: SystemTime,
    progress: Progress,
    /// Not yet sent to its charts.
    unsent: bool,
}

/// What is remembered of one JVM between collections.
#[derive(Default)]
struct Memory {
    sightings: u32,
    /// Outer `None`: the command line was not known yet.
    launch: Option<Option<LaunchName>>,
    /// The JVM's clock, when its value was first seen, and whether it had moved.
    timer: Option<(u64, Duration, bool)>,
    latest: Option<Latest>,
    /// Whether the counters sent last had no rate yet; `None` if there were none.
    baseline: Option<bool>,
}

/// Where a detected JVM counts in the coverage chart; the order of its dimensions.
#[derive(Clone, Copy)]
enum Coverage {
    Complete,
    Partial,
    Unavailable,
    Waiting,
    Excluded,
    Expired,
}

#[derive(Default)]
struct Tally([u64; 6]);

impl Tally {
    fn add(&mut self, coverage: Coverage, count: u64) {
        if let Some(sum) = self.0.get_mut(coverage as usize) {
            *sum += count;
        }
    }
}

/// The collection that rows are made for.
#[derive(Clone, Copy)]
struct Cycle<'a> {
    candidates: &'a [Candidate],
    complete: bool,
    now: Duration,
}

/// What the rows of one collection come to.
#[derive(Default)]
struct Totals {
    coverage: Tally,
    /// JVMs without charts because of the limits.
    limited: u64,
    /// JVMs beyond those that are read.
    deferred: u64,
}

impl Memory {
    /// Takes a finished job in, read at `at` since boot.
    fn accept(&mut self, finished: &Finished, at: Duration, lifetime: Duration) {
        let mut outcome = finished.outcome;
        let mut progress = Progress::Unknown;
        if let Ok(reading) = &outcome {
            match self.progress(reading.ticks, at, lifetime) {
                Some(judged) => progress = judged,
                None => outcome = Err(Miss::BadReply),
            }
        }
        self.latest = Some(Latest {
            outcome,
            at,
            wall: finished.wall,
            progress,
            unsent: true,
        });
    }

    /// Judges the JVM's clock: one that stands still for a whole lifetime is a stopped JVM.
    fn progress(&mut self, ticks: Signal, now: Duration, lifetime: Duration) -> Option<Progress> {
        let Some(ticks) = ticks.value() else {
            return Some(Progress::Unknown);
        };
        match self.timer {
            // a clock that goes back is not this JVM's
            Some((seen, ..)) if ticks < seen => None,
            Some((seen, since, _)) if ticks == seen => {
                Some(if now.saturating_sub(since) >= lifetime {
                    Progress::Stalled
                } else {
                    Progress::Repeated
                })
            }
            previous => {
                self.timer = Some((ticks, now, previous.is_some()));
                Some(if previous.is_some() {
                    Progress::Advancing
                } else {
                    Progress::Unknown
                })
            }
        }
    }
}

pub struct Monitor {
    options: Options,
    pool: Pool,
    histories: Histories,
    memory: HashMap<Owner, Memory>,
    table: Table,
    /// After this PID the reading goes on when there are more JVMs than can be read.
    cursor: u32,
    /// There is a JVM, or was until a moment ago.
    active: bool,
    empty_since: Option<Duration>,
    /// The charts of the host that are defined.
    defined: HashSet<&'static str>,
}

impl Monitor {
    pub fn new(options: Options) -> Result<Monitor, StartError> {
        if rustix::process::getuid().is_root() || rustix::process::getgid().is_root() {
            return Err(StartError::Root);
        }
        let actions = procfs::record("/proc/sys/kernel/seccomp/actions_avail".as_ref());
        if seccompiler::TargetArch::try_from(std::env::consts::ARCH).is_err() {
            return Err(StartError::Processor);
        }
        if !actions.is_some_and(|a| String::from_utf8_lossy(&a).contains("kill_process")) {
            return Err(StartError::Kernel);
        }
        let proc = &options.proc_root;
        let boot_id = procfs::record(&proc.join("sys/kernel/random/boot_id"))
            .map(|id| String::from_utf8_lossy(&id).trim().replace('-', ""))
            .unwrap_or_default();
        let boot_seconds = procfs::record(&proc.join("stat")).and_then(|stat| {
            String::from_utf8_lossy(&stat)
                .lines()
                .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok())
        });
        let clock_ticks = rustix::param::clock_ticks_per_second();
        Ok(Monitor {
            pool: Pool::new(proc.clone(), options.reader.clone()),
            histories: Histories::new(boot_id, clock_ticks),
            memory: HashMap::new(),
            table: Table::new(options.interval, boot_seconds, clock_ticks),
            options,
            cursor: 0,
            active: false,
            empty_since: None,
            defined: HashSet::new(),
        })
    }

    /// The view that answers the Function; it may be given to another thread.
    pub fn table(&self) -> Table {
        self.table.clone()
    }

    /// One collection. `processes` holds what apps.plugin saw; `complete` is false when it could
    /// not read all of them, so that nothing may be concluded from a missing one.
    ///
    /// Never waits for a JVM: the values are those read since the last call.
    pub fn collect(&mut self, processes: &[Process<'_>], complete: bool) -> Report {
        self.collect_at(processes, complete, since_boot())
    }

    /// [`Monitor::collect`] with the caller's time since boot.
    pub fn collect_at(
        &mut self,
        processes: &[Process<'_>],
        complete: bool,
        now: Duration,
    ) -> Report {
        let (jvms, excluded) = monitored(processes);
        let candidates: Vec<Candidate> = jvms.iter().map(|p| self.observe(p)).collect();
        let owners: HashSet<Owner> = candidates.iter().map(|c| c.owner).collect();
        self.memory.retain(|owner, _| owners.contains(owner));
        self.absorb(now);

        let mut charts = Vec::new();
        if complete {
            charts = self.histories.retire(&candidates);
        }
        let goes_idle = self.presence(!jvms.is_empty(), complete, now);
        if !self.active {
            if goes_idle {
                self.pool.sleep();
                self.host_charts_end(&mut charts);
            }
            self.table.set(Snapshot::default());
            return Report {
                function: false,
                charts,
            };
        }

        let selected = self.select(&candidates, complete);
        let asked: Vec<Owner> = selected
            .iter()
            .filter_map(|&i| Some(candidates.get(i)?.owner))
            .collect();
        self.pool.submit(&asked);

        let mut totals = Totals {
            deferred: (candidates.len() - selected.len()) as u64,
            ..Totals::default()
        };
        totals.coverage.add(Coverage::Excluded, excluded);
        let cycle = Cycle {
            candidates: &candidates,
            complete,
            now,
        };
        let mut rows = Vec::new();
        for &index in &selected {
            if let Some(&process) = jvms.get(index) {
                let row = self.row(cycle, index, process, &mut totals, &mut charts);
                rows.extend(row);
            }
        }

        let (reader, failures) = self.pool.state();
        self.host_charts(&mut charts, complete, &totals, reader, failures);
        self.table.set(Snapshot {
            taken: Some(now),
            partial: !complete,
            deferred: totals.deferred,
            excluded,
            reader,
            rows,
        });
        Report {
            function: true,
            charts,
        }
    }

    /// Waits until every JVM asked for was read, or `limit` has passed. For tests.
    #[doc(hidden)]
    pub fn settle(&self, limit: Duration) -> bool {
        self.pool.settle(limit)
    }

    /// Takes in what the pool finished.
    fn absorb(&mut self, now: Duration) {
        let lifetime = self.options.interval * 3 / 2;
        let instant = Instant::now();
        for finished in self.pool.take() {
            if let Some(memory) = self.memory.get_mut(&finished.owner) {
                let age = instant.saturating_duration_since(finished.read);
                memory.accept(&finished, now.saturating_sub(age), lifetime);
            }
        }
    }

    /// The table row of one JVM; its charts are added if it has a new reading.
    fn row(
        &mut self,
        cycle: Cycle<'_>,
        index: usize,
        process: &Process<'_>,
        totals: &mut Totals,
        charts: &mut Vec<Chart>,
    ) -> Option<Row> {
        let Cycle {
            candidates,
            complete,
            now,
        } = cycle;
        let candidate = candidates.get(index)?;
        let lifetime = self.options.interval * 3 / 2;
        let hangs = self.pool.hangs(candidate.owner);
        let memory = self.memory.get_mut(&candidate.owner)?;

        let latest = memory.latest.as_mut();
        let last_read = latest.as_ref().map(|l| (l.at, epoch_ms(l.wall)));
        let usable = latest.filter(|l| now.saturating_sub(l.at) <= lifetime);
        let mut outcome = None;
        let mut progress = Progress::Unknown;
        let mut unsent = None;
        if let Some(latest) = usable {
            outcome = Some(latest.outcome);
            progress = latest.progress;
            unsent = std::mem::take(&mut latest.unsent).then_some(latest.wall);
        } else if hangs {
            outcome = Some(Err(Miss::TimedOut));
        }
        let reading = match outcome {
            Some(Ok(reading)) => Some(reading),
            _ => None,
        };
        let fresh = reading.filter(|_| progress != Progress::Stalled);

        let selection = self
            .histories
            .select(candidates, index, complete, fresh.is_some(), now);
        let labels = candidate.role.labels(reading.map_or(0, |r| r.java_major));
        let admitted = selection.admission == Admission::Admitted;
        if let (Some(reading), Some(wall), true) = (fresh, unsent, admitted) {
            let published = self.histories.publish(&selection, &reading, labels.clone());
            memory.baseline = counters(&reading).then_some(published.baseline);
            charts.extend(published.charts.into_iter().map(|mut chart| {
                chart.read_at = (!chart.values.is_empty()).then_some(wall);
                chart
            }));
        }
        totals.limited += u64::from(selection.admission == Admission::Limited);

        let expired = outcome.is_none() && last_read.is_some();
        let timed_out = matches!(outcome, Some(Err(Miss::TimedOut)));
        let coverage = if expired || timed_out || progress == Progress::Stalled {
            Coverage::Expired
        } else if outcome.is_none() || selection.admission == Admission::Observing {
            Coverage::Waiting
        } else {
            match fresh {
                Some(reading) if admitted && complete_signals(&reading) => Coverage::Complete,
                Some(_) if admitted => Coverage::Partial,
                _ => Coverage::Unavailable,
            }
        };
        totals.coverage.add(coverage, 1);

        let contexts = selection.key.as_deref().map(|k| self.histories.contexts(k));
        Some(Row {
            labels,
            pid: process.pid,
            start_ticks: process.start_ticks,
            rss_bytes: process.rss_bytes,
            outcome,
            progress,
            admission: selection.admission,
            key: selection.key,
            last_read,
            baseline: fresh.and(memory.baseline),
            contexts: contexts.unwrap_or_default(),
        })
    }

    fn host_charts(
        &mut self,
        charts: &mut Vec<Chart>,
        complete: bool,
        totals: &Totals,
        reader: ReaderState,
        failures: Failures,
    ) {
        let deferred = totals.deferred;
        let discovery = [
            u64::from(complete && deferred == 0),
            u64::from(!complete),
            // apps.plugin does not collect at all when it cannot list processes
            0,
            u64::from(deferred > 0),
        ];
        self.host_chart(charts, &DISCOVERY, &discovery);
        let states = [
            ReaderState::Offline,
            ReaderState::Online,
            ReaderState::Lost,
            ReaderState::Incompatible,
        ];
        let mut online = [0; 5];
        for (slot, state) in online.iter_mut().zip(states) {
            *slot = u64::from(state == reader);
        }
        self.host_chart(charts, &READER, &online);
        self.host_chart(charts, &OMISSIONS, &[deferred, totals.limited, 0]);
        self.host_chart(charts, &COVERAGE, &totals.coverage.0);
        let failures = [
            failures.timeouts,
            failures.exits,
            failures.invalid_replies,
            failures.startup,
            failures.transport,
        ];
        self.host_chart(charts, &FAILURES, &failures);
    }

    /// Updates what is known of one JVM and says what it is part of.
    fn observe(&mut self, process: &Process<'_>) -> Candidate {
        let owner = Owner {
            pid: process.pid,
            start_ticks: process.start_ticks,
            uid: process.uid,
        };
        let memory = self.memory.entry(owner).or_default();
        memory.sightings = (memory.sightings + 1).min(SIGHTINGS);
        if memory.launch.is_none() && !process.command_line.is_empty() {
            memory.launch = Some(launch_name(process.command_line));
        }
        Candidate {
            owner,
            role: role(process, memory.launch.clone().flatten()),
            sightings: memory.sightings,
        }
    }

    /// Returns true when the last JVM has been gone for the whole grace period.
    fn presence(&mut self, any: bool, complete: bool, now: Duration) -> bool {
        if any {
            self.active = true;
            self.empty_since = None;
        } else if self.active && complete {
            let since = *self.empty_since.get_or_insert(now);
            if now.saturating_sub(since) >= IDLE_GRACE {
                self.active = false;
                return true;
            }
        }
        false
    }

    /// The JVMs to read now: those with charts, then the others in turn.
    fn select(&mut self, candidates: &[Candidate], complete: bool) -> Vec<usize> {
        let (mut selected, mut others): (Vec<usize>, Vec<usize>) = (0..candidates.len())
            .partition(|&i| candidates.get(i).is_some_and(|c| self.histories.holds(c)));
        let cursor = self.cursor;
        let pid = |i: &usize| candidates.get(*i).map_or(0, |c| c.owner.pid);
        others.sort_by_key(|i| (pid(i) <= cursor, pid(i)));
        let room = MAX_HISTORIES.saturating_sub(selected.len());
        let clipped = others.len() > room;
        others.truncate(room);
        if complete {
            self.cursor = match others.last() {
                Some(last) if clipped => pid(last),
                _ => 0,
            };
        }
        selected.truncate(MAX_HISTORIES);
        selected.extend(others);
        selected.sort_unstable();
        selected
    }

    fn host_chart(&mut self, charts: &mut Vec<Chart>, def: &'static ChartDef, values: &[u64]) {
        charts.push(Chart {
            def,
            jvm: None,
            define: self.defined.insert(def.name),
            obsolete: false,
            labels: Vec::new(),
            values: def
                .dimensions
                .iter()
                .map(|d| d.name)
                .zip(values.iter().copied())
                .collect(),
            read_at: None,
        });
    }

    fn host_charts_end(&mut self, charts: &mut Vec<Chart>) {
        for def in [&DISCOVERY, &READER, &OMISSIONS, &COVERAGE, &FAILURES] {
            if self.defined.remove(def.name) {
                charts.push(Chart {
                    def,
                    jvm: None,
                    define: true,
                    obsolete: true,
                    labels: Vec::new(),
                    values: Vec::new(),
                    read_at: None,
                });
            }
        }
    }
}

/// The JVMs to monitor among the processes, in the order of their PIDs, and the number of those
/// of root.
fn monitored<'a, 'p>(processes: &'a [Process<'p>]) -> (Vec<&'a Process<'p>>, u64) {
    let mut excluded = 0;
    let mut jvms = Vec::new();
    for process in processes {
        // an exited process stays in /proc until its parent waits for it
        if process.command != crate::COMMAND || matches!(process.state, 'Z' | 'X') {
            continue;
        }
        if process.uid == 0 {
            excluded += 1;
        } else if process.pid != 0 && process.start_ticks != 0 && process.uid != u32::MAX {
            jvms.push(process);
        }
    }
    jvms.sort_by_key(|p| p.pid);
    (jvms, excluded)
}

fn epoch_ms(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Whether the reading has any counter.
fn counters(reading: &Reading) -> bool {
    reading.young_collections.value().is_some()
        || reading.full_collections.value().is_some()
        || reading.g1_concurrent_phases.value().is_some()
}

/// Everything that this kind of JVM can report was read.
pub(crate) fn complete_signals(reading: &Reading) -> bool {
    let has = |s: Signal| s.value().is_some();
    let phases = reading.policy != Policy::G1 || reading.java_major < 11;
    has(reading.heap_used_bytes)
        && has(reading.live_threads)
        && has(reading.loaded_classes)
        && has(reading.young_collections)
        && has(reading.full_collections)
        && (phases || has(reading.g1_concurrent_phases))
}
