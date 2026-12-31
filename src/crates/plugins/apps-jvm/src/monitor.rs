// SPDX-License-Identifier: GPL-3.0-or-later
//! One collection: which processes are read, what became of each, and the charts and table rows
//! that follow.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::charts::{COVERAGE, ChartDef, DISCOVERY, FAILURES, OMISSIONS, READER};
use crate::history::{Admission, Candidate, Histories, MAX_HISTORIES, SIGHTINGS};
use crate::identity::{Namespace, role};
use crate::launch::{LaunchName, launch_name};
use crate::perfdata::{Policy, Reading, Signal};
use crate::pool::{Miss, Pool, ReaderState};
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
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StartError::Root => "the real user or group is root",
            StartError::Kernel => "the kernel has no seccomp action to kill a process",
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
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What is remembered of one JVM between collections.
#[derive(Default)]
struct Memory {
    sightings: u32,
    /// Outer `None`: the command line was not read yet.
    launch: Option<Option<LaunchName>>,
    /// The JVM's clock, when its value was first seen, and whether it had moved.
    timer: Option<(u64, Duration, bool)>,
    /// Time since boot and wall clock in milliseconds of the last reading.
    last_read: Option<(Duration, u64)>,
}

impl Memory {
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
    /// Returns within half the interval.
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
        let lifetime = self.options.interval * 3 / 2;
        let mut excluded = 0;
        let mut jvms: Vec<&Process<'_>> = Vec::new();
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

        let candidates: Vec<Candidate> = jvms.iter().map(|p| self.observe(p)).collect();
        let owners: HashSet<Owner> = candidates.iter().map(|c| c.owner).collect();
        self.memory.retain(|owner, _| owners.contains(owner));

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
        let deferred = candidates.len() - selected.len();
        let to_read: Vec<Owner> = selected
            .iter()
            .filter_map(|&i| Some(candidates.get(i)?.owner))
            .collect();
        let mut outcomes = self.pool.read(&to_read, self.options.interval / 2);
        let (reader, failures) = self.pool.state();

        let mut rows = Vec::new();
        let mut coverage = [0u64; 6];
        coverage[4] = excluded;
        let mut limited = 0;
        for &index in &selected {
            let (Some(candidate), Some(&process)) = (candidates.get(index), jvms.get(index)) else {
                continue;
            };
            let memory = self.memory.entry(candidate.owner).or_default();
            let mut outcome = outcomes.remove(&candidate.owner);
            let mut progress = Progress::Unknown;
            if let Some(Ok(reading)) = &outcome {
                match memory.progress(reading.ticks, now, lifetime) {
                    Some(judged) => {
                        progress = judged;
                        memory.last_read = Some((now, wall_ms()));
                    }
                    None => outcome = Some(Err(Miss::BadReply)),
                }
            }
            let last_read = memory.last_read;
            let reading = match &outcome {
                Some(Ok(reading)) => Some(*reading),
                _ => None,
            };
            let fresh = reading.filter(|_| progress != Progress::Stalled);
            let selection =
                self.histories
                    .select(&candidates, index, complete, fresh.is_some(), now);
            let labels = candidate.role.labels(reading.map_or(0, |r| r.java_major));
            let mut baseline = None;
            if let Some(reading) = &fresh {
                if selection.admission == Admission::Admitted {
                    let published = self.histories.publish(&selection, reading, labels.clone());
                    let counted = reading.young_collections.value().is_some()
                        || reading.full_collections.value().is_some()
                        || reading.g1_concurrent_phases.value().is_some();
                    baseline = counted.then_some(published.baseline);
                    charts.extend(published.charts);
                }
            }
            limited += u64::from(selection.admission == Admission::Limited);

            let timed_out = matches!(outcome, Some(Err(Miss::TimedOut)));
            let slot = if timed_out || progress == Progress::Stalled {
                5
            } else if outcome.is_none() || selection.admission == Admission::Observing {
                3
            } else {
                match (&fresh, selection.admission) {
                    (Some(reading), Admission::Admitted) => usize::from(!complete_signals(reading)),
                    _ => 2,
                }
            };
            if let Some(count) = coverage.get_mut(slot) {
                *count += 1;
            }

            let contexts = selection.key.as_deref().map(|k| self.histories.contexts(k));
            rows.push(Row {
                labels,
                pid: process.pid,
                start_ticks: process.start_ticks,
                rss_bytes: process.rss_bytes,
                outcome,
                progress,
                admission: selection.admission,
                key: selection.key,
                last_read,
                baseline,
                contexts: contexts.unwrap_or_default(),
            });
        }

        let discovery_partial = !complete;
        self.host_chart(
            &mut charts,
            &DISCOVERY,
            &[
                u64::from(complete && deferred == 0),
                u64::from(discovery_partial),
                0,
                u64::from(deferred > 0),
            ],
        );
        let mut states = [0; 5];
        let state = match reader {
            ReaderState::Offline => 0,
            ReaderState::Online => 1,
            ReaderState::Lost => 2,
            ReaderState::Incompatible => 3,
        };
        if let Some(slot) = states.get_mut(state) {
            *slot = 1;
        }
        self.host_chart(&mut charts, &READER, &states);
        self.host_chart(&mut charts, &OMISSIONS, &[deferred as u64, limited, 0]);
        self.host_chart(&mut charts, &COVERAGE, &coverage);
        self.host_chart(
            &mut charts,
            &FAILURES,
            &[
                failures.timeouts,
                failures.exits,
                failures.invalid_replies,
                failures.startup,
                failures.transport,
            ],
        );

        self.table.set(Snapshot {
            taken: Some(now),
            partial: discovery_partial,
            deferred: deferred as u64,
            excluded,
            reader,
            rows,
        });
        Report {
            function: true,
            charts,
        }
    }

    /// Updates what is known of one JVM and says what it is part of.
    fn observe(&mut self, process: &Process<'_>) -> Candidate {
        let owner = Owner {
            pid: process.pid,
            start_ticks: process.start_ticks,
            uid: process.uid,
        };
        let proc = &self.options.proc_root;
        let namespace = |pid: u32| {
            let status = procfs::record(&proc.join(format!("{pid}/status")));
            let pids = status.as_deref().and_then(procfs::namespace_pids);
            pids.map_or_else(Namespace::default, |pids| Namespace {
                depth: pids.len(),
                inner_pid: pids.last().copied().unwrap_or(0),
            })
        };
        let own = namespace(process.pid);
        let parent = process
            .parent
            .as_ref()
            .map(|p| namespace(p.pid))
            .unwrap_or_default();

        let memory = self.memory.entry(owner).or_default();
        memory.sightings = (memory.sightings + 1).min(SIGHTINGS);
        if memory.launch.is_none() {
            let command_line = procfs::record(&proc.join(format!("{}/cmdline", process.pid)));
            // the PID may belong to another process by now
            let stat = procfs::record(&proc.join(format!("{}/stat", process.pid)));
            let identity = Some((process.pid, crate::COMMAND.as_bytes(), process.start_ticks));
            if stat.as_deref().and_then(procfs::stat_identity) == identity {
                memory.launch = command_line
                    .filter(|line| !line.is_empty())
                    .map(|line| launch_name(&line));
            }
        }
        Candidate {
            owner,
            role: role(process, own, parent, memory.launch.clone().flatten()),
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
                });
            }
        }
    }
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
