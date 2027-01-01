// SPDX-License-Identifier: GPL-3.0-or-later
//! The space on what is mounted: drives, volumes in directories, and the shared volumes of a cluster.
//!
//! Each tick asks every volume for its size, in calls that may hang: on a share whose server is gone, on a broken disk. So
//! helper threads make them ([`Prober`]). One that answers late is from then on not waited for, and while it does not
//! answer it is not asked again. The performance counters know most volumes too, in MiB: that is used instead.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use nd_collect_framework::perf::{Object, Query, Reader, Row};
use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

use super::{
    registry::{GRACE, Registry, Scan},
    system,
};
use crate::{
    ChartDef, Charts, Cx, Failure, Instance, Module, Table, dim,
    modules::{
        common::probe::{Call, Prober, Wait},
        windows::{Collector, Env, names},
    },
};

const GIB: i32 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

/// How long an answer is waited for, and how slow a volume may be that is waited for the next time.
const PATIENCE: Duration = Duration::from_millis(200);
const SLOW: Duration = Duration::from_millis(50);
/// Volumes that hang at the same time; further ones are not asked.
const MAX_HELPERS: usize = 64;
const SCAN_EVERY: Duration = Duration::from_secs(60);

static LOGICAL_DISK: Object = Object {
    name: "LogicalDisk",
    counters: &["% Free Space"],
};

/// In bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Space {
    pub free: u64,
    pub total: u64,
}

static DISK_SPACE: [ChartDef<Space>; 1] = [ChartDef {
    type_id: "disk_space",
    id: "{}",
    context: "disk.space",
    family: "{}",
    title: "Disk Space Usage",
    units: "GiB",
    priority: 2023,
    dims: &[
        dim("avail").scale(1, GIB).absolute(|s| s.free.into()),
        // the free space of the counters can be more than the size
        dim("used")
            .scale(1, GIB)
            .absolute(|s| s.total.saturating_sub(s.free).into()),
    ],
    ..ChartDef::STACKED
}];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileSystem {
    pub name: String,
    pub serial: u32,
    pub is_read_only: bool,
}

/// The label of a drive for discs.
pub(super) const OPTICAL: &str = "cdrom";

/// What a volume says of itself.
pub(super) struct Look {
    /// The label `drive_type`.
    pub drive: &'static str,
    pub space: io::Result<Space>,
    pub file_system: io::Result<FileSystem>,
}

/// What is asked of Windows. Every call may hang.
pub(super) trait Machine: Send + Sync + 'static {
    fn scan(&self) -> io::Result<Scan>;
    /// `path` is the root of a volume.
    fn look(&self, path: &Path) -> io::Result<Look>;
}

/// `C:` is asked as `C:\`, and a volume without a path as `\\.\HarddiskVolume1\`.
fn root_of(name: &str) -> PathBuf {
    if name.contains([':', '\\']) {
        format!(r"{name}\").into()
    } else {
        format!(r"\\.\{name}\").into()
    }
}

/// The free space in the counters: a fraction of two numbers of MiB.
fn counted(row: &Row) -> Option<Space> {
    let sample = row.sample("% Free Space")?;
    Some(Space {
        free: sample.value.checked_mul(MIB)?,
        total: sample.base?.checked_mul(MIB)?,
    })
}

struct Volume {
    charts: Charts<Space>,
    drive: &'static str,
    /// The last one that could be read.
    file_system: Option<FileSystem>,
    /// There is never a second call beside it.
    pending: Option<Call<Look>>,
    is_slow: bool,
    /// Windows does not list it among the mounted ones: only the performance counters have it.
    is_only_counted: bool,
    /// The last time it had a value.
    alive: Duration,
    trouble_shown: bool,
}

impl Volume {
    fn instance(&self, name: &str) -> Instance {
        let id = if name.contains('\\') {
            names::with_hash(name)
        } else {
            name.to_owned()
        };
        let known = self.file_system.as_ref();
        let file_system = known.map_or("unknown".into(), |f| f.name.to_lowercase());
        let mode = if self.is_read_only() { "ro" } else { "rw" };
        let instance = Instance::new(id)
            .family(name)
            .label("mount_point", name)
            .label("drive_type", self.drive)
            .label("filesystem", file_system)
            .label("rw_mode", mode)
            .label(
                "serial_number",
                format!("0x{:X}", known.map_or(0, |f| f.serial)),
            );
        // other names stay as they are, as with C
        if name.contains('\\') {
            instance.sanitized()
        } else {
            instance
        }
    }

    fn is_read_only(&self) -> bool {
        self.file_system.as_ref().is_some_and(|f| f.is_read_only)
    }

    /// Something happened that a user wants to read once, until it is over.
    fn trouble(&mut self, name: &str, what: std::fmt::Arguments<'_>) {
        if !std::mem::replace(&mut self.trouble_shown, true) {
            tracing::warn!("volume '{name}': {what}");
        }
    }

    /// Takes the answer, if there is one.
    fn take(&mut self, name: &str, answer: Wait<Look>) -> Option<Space> {
        let look = match answer {
            Wait::Done(look, taken) => {
                self.is_slow = taken > SLOW;
                look
            }
            Wait::Late(call) => {
                self.is_slow = true;
                self.pending = Some(call);
                self.trouble(name, format_args!("it is slow to answer"));
                return None;
            }
            Wait::Unasked => return None,
        };
        let result = look.and_then(|look| {
            self.drive = look.drive;
            if let Ok(file_system) = look.file_system {
                self.file_system = Some(file_system);
            }
            look.space
        });
        match result {
            Ok(space) => {
                self.trouble_shown &= self.is_slow;
                Some(space)
            }
            Err(error) => {
                // a drive without a disc is no trouble
                if self.drive != OPTICAL {
                    self.trouble(name, format_args!("cannot read its size: {error}"));
                }
                None
            }
        }
    }

    fn show(&mut self, cx: &Cx<'_>, name: &str, space: Option<Space>) {
        // they are full from the start, and would alarm for ever
        if self.drive == OPTICAL || self.is_read_only() {
            self.charts.obsolete();
        } else if let Some(space) = space {
            self.alive = cx.tick.uptime;
            self.charts.set_instance(self.instance(name));
            self.charts.update(cx, &space);
        } else if cx.tick.uptime.saturating_sub(self.alive) >= GRACE {
            self.charts.obsolete();
        }
    }
}

pub(super) struct Volumes {
    query: Query,
    logical: Reader,
    excluded: SimplePattern,
    table: Table<Space>,
    prober: Prober<dyn Machine>,
    scan: Option<Call<Scan>>,
    scan_at: Duration,
    scan_failed: bool,
    registry: Registry,
    /// By the name of their charts.
    volumes: IndexMap<String, Volume>,
}

impl Volumes {
    pub(super) fn new(env: &Env, machine: Arc<dyn Machine>) -> Self {
        let option = env.options().text("exclude space metrics on paths", "");
        Self {
            query: env.shared().perflib.query(&[&LOGICAL_DISK]),
            logical: Reader::new(&LOGICAL_DISK),
            excluded: SimplePattern::new(option, Separators::Whitespace, PrefixMode::Exact, false),
            table: env.table(&DISK_SPACE),
            prober: Prober::new(machine, env.stop().clone(), MAX_HELPERS),
            scan: None,
            scan_at: Duration::ZERO,
            scan_failed: false,
            registry: Registry::default(),
            volumes: IndexMap::new(),
        }
    }

    /// Begins a scan each minute, and takes it when it is done. A tick waits for it only when it begins it.
    fn refresh(&mut self, now: Duration) {
        let mut until = Instant::now();
        if self.scan.is_none() && now >= self.scan_at {
            until += PATIENCE;
            self.scan_at = now + SCAN_EVERY;
            self.scan = self.prober.call(Path::new(""), |machine, _| machine.scan());
        }
        let Some(call) = self.scan.take() else { return };
        let result = match call.wait(until) {
            Wait::Done(result, _) => result,
            Wait::Late(call) => {
                self.scan = Some(call);
                return;
            }
            Wait::Unasked => return,
        };
        let failed = match result {
            Ok(scan) => {
                let why = (!scan.is_complete).then(|| "some are missing".to_owned());
                self.registry.update(scan, now, &self.excluded);
                why
            }
            // what is known stays
            Err(error) => Some(error.to_string()),
        };
        if let Some(why) = &failed
            && !self.scan_failed
        {
            tracing::warn!("cannot list the volumes: {why}");
        }
        self.scan_failed = failed.is_some();
    }

    /// What the performance counters say; None when they say nothing about any volume.
    fn counted(
        &mut self,
        now: Duration,
    ) -> Result<Option<IndexMap<String, Option<Space>>>, Failure> {
        let snapshot = self.query.read(now)?;
        let Some(rows) = self.logical.read(&snapshot)? else {
            return Ok(None);
        };
        let named = rows.iter().filter(|row| !row.is_total()).filter_map(|row| {
            let name = self.registry.name_of(row.name(), &self.excluded)?;
            Some((name.to_owned(), counted(row)))
        });
        Ok(Some(named.collect()))
    }

    /// Asks the volumes that are not at a call already, and waits only for those that were fast.
    fn ask(&mut self) -> Vec<Option<Space>> {
        let mut sizes = vec![None; self.volumes.len()];
        let mut fast = Vec::new();
        for (at, (name, volume)) in self.volumes.iter_mut().enumerate() {
            let look = |machine: &dyn Machine, path: &Path| machine.look(path);
            if volume.is_slow && volume.pending.is_none() {
                volume.pending = self.prober.call(&root_of(name), look);
            }
            if let Some(call) = volume.pending.take() {
                sizes[at] = volume.take(name, call.wait(Instant::now()));
            } else if !volume.is_slow {
                fast.push(at);
            }
        }
        let paths = fast.iter().filter_map(|at| self.volumes.get_index(*at));
        let paths = paths.map(|(name, _)| root_of(name)).collect();
        let answers = self
            .prober
            .call_all(paths, |machine, path| machine.look(path), PATIENCE);
        for (at, answer) in fast.into_iter().zip(answers) {
            if let Some((name, volume)) = self.volumes.get_index_mut(at) {
                sizes[at] = volume.take(name, answer);
            }
        }
        sizes
    }
}

impl Collector for Volumes {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self::new(env, system::machine())))
    }
}

impl Module for Volumes {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let now = cx.tick.uptime;
        self.refresh(now);
        // without the counters the volumes themselves are asked nevertheless
        let counted = self.counted(now);
        let rows = counted.as_ref().ok().and_then(Option::as_ref);

        let in_rows = rows
            .into_iter()
            .flat_map(IndexMap::keys)
            .map(String::as_str);
        let there: Vec<&str> = in_rows.chain(self.registry.paths()).collect();
        for name in &there {
            if !self.volumes.contains_key(*name) {
                let volume = Volume {
                    charts: self.table.charts(Instance::default()),
                    drive: "unknown",
                    file_system: None,
                    pending: None,
                    is_slow: false,
                    is_only_counted: false,
                    alive: now,
                    trouble_shown: false,
                };
                self.volumes.insert((*name).to_owned(), volume);
            }
        }
        self.volumes.retain(|name, volume| {
            let is_there = if there.contains(&name.as_str()) {
                volume.is_only_counted = !self.registry.paths().any(|path| path == name);
                true
            } else {
                // it is not gone because the counters are
                let is_recent = now.saturating_sub(volume.alive) < GRACE;
                volume.is_only_counted && rows.is_none() && is_recent
            };
            if !is_there {
                volume.charts.obsolete();
            }
            is_there
        });

        let sizes = self.ask();
        for ((name, volume), size) in self.volumes.iter_mut().zip(sizes) {
            let counted = || rows.and_then(|rows| rows.get(name).copied().flatten());
            volume.show(cx, name, size.or_else(counted));
        }
        counted.map(|_| ())
    }
}
