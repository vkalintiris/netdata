// SPDX-License-Identifier: GPL-3.0-or-later
//! The record of cgroups: what discovery knows, for the charts, the Functions and the servers of other plugins.
//!
//! Discovery publishes an immutable [`Snapshot`] at the end of each scan into the [`Registry`]. A reader takes it with
//! [`Registry::snapshot`] and keeps it as long as it likes: nothing in it changes, and discovery does not wait for it.

use std::{
    io,
    io::{Read, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    time::{Duration, Instant},
};

use nd_text::pattern::SimplePattern;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

use crate::modules::linux::ContainerInterface;
use crate::{Label, Stop};

/// What runs a cgroup. The numbers are those of the protocol of `netipc`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u16)]
pub enum Orchestrator {
    #[default]
    Unknown = 0,
    Systemd = 1,
    Docker = 2,
    Kubernetes = 3,
    Kvm = 4,
    Lxc = 5,
    Podman = 6,
    Nspawn = 7,
}

/// Why a cgroup is not monitored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disabled {
    /// The helper of names said `ignore="true"`.
    Label,
    /// `enable by default cgroups names matching`.
    Name,
    /// `enable by default cgroups matching`.
    Path,
    /// Another enabled cgroup of the same kind has the same chart id. It takes its place when that one is gone.
    Duplicate,
    /// The chart id is too long.
    ChartId,
    /// The helper of names said never, or could not be run.
    Helper,
    /// The container that only holds the network of a Kubernetes pod.
    Pause,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Found, and not yet decided: its name is still asked for.
    #[default]
    Pending,
    /// Read it and make its charts.
    Enabled,
    Disabled(Disabled),
}

/// One cgroup at one moment.
#[derive(Clone, Debug, Default)]
pub struct Cgroup {
    /// It stays while the directory is there, and no other cgroup ever has it. Keep state of samples and charts by it.
    pub instance: u64,
    /// The path within the hierarchy, as `/system.slice/ssh.service`; the root is `/`.
    pub id: String,
    /// What users see; the id until it has a better one.
    pub name: String,
    /// The name as a part of a chart id.
    pub chart_id: String,
    /// A systemd service, which has the charts of services.
    pub service: bool,
    pub orchestrator: Orchestrator,
    pub state: State,
    /// Of its charts, sanitized.
    pub labels: Vec<Label>,
    /// Those of a container; their traffic is published by the module of `/proc/net/dev`.
    pub interfaces: Vec<(String, Arc<ContainerInterface>)>,
}

impl Cgroup {
    pub fn is_enabled(&self) -> bool {
        self.state == State::Enabled
    }
    /// Discovery is done with it: its name and labels will not change.
    pub fn is_known(&self) -> bool {
        self.state != State::Pending
    }
    fn prefix(&self) -> &'static str {
        if self.service { "systemd_" } else { "cgroup_" }
    }
    /// The type of its charts.
    pub fn chart_type(&self) -> String {
        if self.chart_id.is_empty() || self.chart_id == "/" {
            "cgroup_root".into()
        } else {
            format!("{}{}", self.prefix(), self.chart_id)
        }
    }
    /// Its name for other plugins; it differs from [`Self::chart_type`] only for the root.
    pub fn ipc_name(&self) -> String {
        format!("{}{}", self.prefix(), self.chart_id)
    }
    /// What stands before `cgroup.` in its contexts.
    pub fn context_prefix(&self) -> &'static str {
        match self.orchestrator {
            Orchestrator::Kubernetes => "k8s.",
            _ => "",
        }
    }
    /// The bits that other plugins get.
    pub fn options(&self, unified: bool) -> u32 {
        let duplicate = self.state == State::Disabled(Disabled::Duplicate);
        let excluded = self.state == State::Disabled(Disabled::Label);
        u32::from(duplicate)
            | u32::from(self.service) << 1
            | u32::from(unified) << 2
            | u32::from(excluded) << 3
    }
}

/// Where the files are: the directories under which the ids of cgroups are paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hierarchy {
    /// None when the directory could not be opened, so that there is nothing to read.
    Unified(Option<PathBuf>),
    /// None for a controller whose directory could not be opened.
    Legacy {
        cpuacct: Option<PathBuf>,
        cpuset: PathBuf,
        blkio: Option<PathBuf>,
        memory: Option<PathBuf>,
        pids: PathBuf,
    },
}

/// A directory of a cgroup under a base.
pub fn directory(base: &std::path::Path, id: &str) -> PathBuf {
    let mut path = base.as_os_str().to_owned();
    path.push(id);
    path.into()
}

impl Hierarchy {
    pub fn is_unified(&self) -> bool {
        matches!(self, Self::Unified(_))
    }
    /// The base under which the processes of a cgroup are looked for first, and whose path the helper of interfaces gets.
    pub fn main_base(&self) -> Option<&PathBuf> {
        match self {
            Self::Unified(base) => base.as_ref(),
            Self::Legacy { cpuacct, .. } => cpuacct.as_ref(),
        }
    }
    /// The files `cgroup.procs` of a cgroup, the preferred one first.
    pub fn procs_files<'a>(&'a self, id: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
        let bases = match self {
            Self::Unified(base) => [base.as_ref(), None, None],
            Self::Legacy {
                cpuset,
                blkio,
                memory,
                ..
            } => [Some(cpuset), blkio.as_ref(), memory.as_ref()],
        };
        bases
            .into_iter()
            .flatten()
            .map(move |base| directory(base, id).join("cgroup.procs"))
    }
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    /// The number of the scan; zero before the first one. A scan that asks helpers publishes more than once, with the
    /// same cgroups under this number: more of them are ready each time.
    pub generation: u64,
    pub hierarchy: Hierarchy,
    /// The daemon runs in Kubernetes: CPU shares are charted too.
    pub in_kubernetes: bool,
    /// All that are known, in the order in which they were found.
    pub cgroups: Vec<Arc<Cgroup>>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            generation: 0,
            hierarchy: Hierarchy::Unified(None),
            in_kubernetes: false,
            cgroups: Vec::new(),
        }
    }
}

/// What tells which paths a walk would reach.
pub(super) struct Reach {
    pub search: SimplePattern,
    /// Zero is no limit.
    pub max_depth: usize,
    pub in_kubernetes: bool,
}

pub(super) fn depth(id: &str) -> usize {
    id.bytes().filter(|byte| *byte == b'/').count()
}

#[derive(Debug, Default)]
struct Requests {
    /// A server was asked for a path that is not known.
    lookup: AtomicBool,
    /// A file of a cgroup could not be read.
    read_error: AtomicBool,
}

/// The upper bounds in microseconds of the buckets of durations; a last one takes the rest.
const DURATIONS: [u128; 7] = [1_000, 5_000, 10_000, 50_000, 100_000, 500_000, 1_000_000];

/// What the server of lookups did, for the charts about it.
#[derive(Debug, Default)]
pub(super) struct Lookups {
    responded: AtomicU64,
    failed: AtomicU64,
    /// Scans that a miss asked for, and those that one asked for already.
    signalled: AtomicU64,
    coalesced: AtomicU64,
    durations: [AtomicU64; DURATIONS.len() + 1],
}

/// [`Lookups`] at one time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LookupCounts {
    pub responded: u64,
    pub failed: u64,
    pub signalled: u64,
    pub coalesced: u64,
    pub durations: [u64; DURATIONS.len() + 1],
}

impl Lookups {
    pub fn answered(&self, success: bool, took: Duration) {
        let of = if success {
            &self.responded
        } else {
            &self.failed
        };
        of.fetch_add(1, Relaxed);
        let micros = took.as_micros();
        let at = DURATIONS.partition_point(|bound| micros > *bound);
        if let Some(bucket) = self.durations.get(at) {
            bucket.fetch_add(1, Relaxed);
        }
    }

    pub fn asked_for_scan(&self, sent: bool) {
        let of = if sent {
            &self.signalled
        } else {
            &self.coalesced
        };
        of.fetch_add(1, Relaxed);
    }

    pub fn counts(&self) -> LookupCounts {
        LookupCounts {
            responded: self.responded.load(Relaxed),
            failed: self.failed.load(Relaxed),
            signalled: self.signalled.load(Relaxed),
            coalesced: self.coalesced.load(Relaxed),
            durations: self.durations.each_ref().map(|bucket| bucket.load(Relaxed)),
        }
    }
}

/// What woke the thread of discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    Time,
    Lookup,
}

/// The record that all share: the last snapshot, and requests for a new one. It is in [`Shared`](crate::Shared).
pub struct Registry {
    current: RwLock<Arc<Snapshot>>,
    /// Signalled at each publication, for readers that wait for one.
    published: (Mutex<u64>, Condvar),
    requests: Requests,
    wake: Option<(UnixStream, UnixStream)>,
    reach: OnceLock<Reach>,
    timed_scans: AtomicU64,
    lookup_scans: AtomicU64,
    pub(super) lookups: Lookups,
}

impl Default for Registry {
    fn default() -> Self {
        let wake = UnixStream::pair().ok().filter(|(here, there)| {
            here.set_nonblocking(true).is_ok() && there.set_nonblocking(true).is_ok()
        });
        Self {
            current: RwLock::default(),
            published: Default::default(),
            requests: Requests::default(),
            wake,
            reach: OnceLock::new(),
            timed_scans: AtomicU64::new(0),
            lookup_scans: AtomicU64::new(0),
            lookups: Lookups::default(),
        }
    }
}

impl Registry {
    /// The last one. It never changes; take a new one to see changes.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What a whole scan found: those who wait for one are told.
    pub(super) fn publish(&self, snapshot: Arc<Snapshot>) {
        let generation = snapshot.generation;
        self.publish_part(snapshot);
        let (lock, changed) = &self.published;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = generation;
        changed.notify_all();
    }

    /// What a scan has ready while it asks helpers about the rest.
    pub(super) fn publish_part(&self, snapshot: Arc<Snapshot>) {
        let old = {
            let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *current, snapshot)
        };
        // freed outside of the lock
        drop(old);
    }

    /// Waits until a scan after `generation` was published. False when none was in `patience`.
    pub fn wait_after(&self, generation: u64, patience: Duration) -> bool {
        let (lock, changed) = &self.published;
        let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = changed.wait_timeout_while(guard, patience, |last| *last <= generation);
        waited.is_ok_and(|(_, timeout)| !timeout.timed_out())
    }

    fn signal(&self, flag: &AtomicBool) -> bool {
        let was_pending = flag.swap(true, Release);
        if !was_pending && let Some((_, there)) = &self.wake {
            let mut there = there;
            // a full pipe wakes too
            let _ = there.write(&[0]);
        }
        !was_pending
    }

    /// Asks for a scan now, because a path was asked for that is not in the snapshot. False when one was asked for already.
    pub fn request_scan(&self) -> bool {
        self.signal(&self.requests.lookup)
    }

    /// A file of a cgroup could not be read, so it is probably gone. In Kubernetes, where that is common, it is ignored.
    pub fn read_failed(&self) {
        if !self.reach.get().is_some_and(|reach| reach.in_kubernetes) {
            self.signal(&self.requests.read_error);
        }
    }

    #[cfg(test)]
    pub(super) fn take_read_error(&self) -> bool {
        self.requests.read_error.swap(false, Acquire)
    }

    /// Whether a scan could find this path: it is absolute, not too deep, and each directory above it is searched.
    pub fn can_be_found(&self, path: &str) -> bool {
        let Some(reach) = self.reach.get() else {
            return false;
        };
        if !path.starts_with('/') || (reach.max_depth > 0 && depth(path) > reach.max_depth) {
            return false;
        }
        path.match_indices('/').all(|(at, _)| {
            let ancestor = path.get(..at.max(1)).unwrap_or("/");
            reach.search.matches(ancestor)
        })
    }

    pub(super) fn set_reach(&self, reach: Reach) {
        let _ = self.reach.set(reach);
    }

    /// Scans that the time or a read error started, and those that a lookup started.
    pub fn scans(&self) -> (u64, u64) {
        (
            self.timed_scans.load(Relaxed),
            self.lookup_scans.load(Relaxed),
        )
    }

    pub(super) fn count(&self, why: Why) {
        match why {
            Why::Time => self.timed_scans.fetch_add(1, Relaxed),
            Why::Lookup => self.lookup_scans.fetch_add(1, Relaxed),
        };
    }

    /// Whether a lookup asked for a scan since the last call.
    pub(super) fn take_lookup(&self) -> bool {
        self.requests.lookup.swap(false, Acquire)
    }

    /// Sleeps until a scan is asked for or `until`. None when the collectors stop.
    pub(super) fn wait(&self, stop: &Stop, until: Instant) -> Option<Why> {
        loop {
            if let Some((here, _)) = &self.wake {
                let mut bytes = [0; 64];
                let mut here = here;
                while here.read(&mut bytes).is_ok_and(|count| count > 0) {}
            }
            if stop.is_set() {
                return None;
            }
            if self.take_lookup() {
                return Some(Why::Lookup);
            }
            let left = until.saturating_duration_since(Instant::now());
            if self.requests.read_error.swap(false, Acquire) || left.is_zero() {
                return Some(Why::Time);
            }
            if self.sleep(stop, left).is_err() {
                stop.sleep(Duration::from_millis(500).min(left));
            }
        }
    }

    fn sleep(&self, stop: &Stop, left: Duration) -> io::Result<()> {
        let (Some((here, _)), Some(stopped)) = (&self.wake, stop.fd()) else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        // rounded up, or the last part of a millisecond would be a busy loop
        let timeout = u16::try_from(left.as_millis() + 1).unwrap_or(u16::MAX);
        let mut fds = [
            PollFd::new(here.as_fd(), PollFlags::POLLIN),
            PollFd::new(stopped, PollFlags::POLLIN),
        ];
        match poll(&mut fds, PollTimeout::from(timeout)) {
            Ok(_) | Err(nix::errno::Errno::EINTR) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
