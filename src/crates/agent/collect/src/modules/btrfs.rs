// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/fs/btrfs`. The file systems, their disks and their devices are looked for from time to time, and at once after a
//! file of one could not be read.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    ChartDef, Charts, Cx, Device, Devices, Env, Every, Failure, Instance, Module, ModuleDef, Start,
    Switch, Table, Toggle, Value, dim, number, read_once, signed,
};

pub(super) const MODULE: ModuleDef =
    ModuleDef::proc("/sys/fs/btrfs", "btrfs", Start::Module(start));

const MIB: i32 = 1024 * 1024;

/// The bytes of one kind of block group.
#[derive(Clone, Copy, Default)]
struct Group {
    total: u64,
    used: u64,
    disk_total: u64,
    disk_used: u64,
}

#[derive(Clone, Copy, Default)]
struct Space {
    data: Group,
    metadata: Group,
    system: Group,
    reserved: u64,
    /// The sizes of all disks together; None when they cannot be listed.
    disks: Option<u64>,
}

impl Space {
    fn unallocated(&self) -> Value {
        let allocated = self
            .data
            .disk_total
            .wrapping_add(self.metadata.disk_total)
            .wrapping_add(self.system.disk_total);
        Value::or_gap(self.disks.map(|disks| disks.wrapping_sub(allocated)))
    }
}

#[derive(Clone, Copy, Default)]
struct Commits {
    new: i64,
    /// In hundredths of a percent.
    percentage: i64,
    last_ms: u64,
    max_ms: u64,
}

/// write, read, flush, corruption, generation
type Errors = [u64; 5];
const ERROR_KEYS: [&str; 5] = [
    "write_errs",
    "read_errs",
    "flush_errs",
    "corruption_errs",
    "generation_errs",
];

const fn on_demand(name: &'static str) -> Switch {
    Switch::OnDemand(name, Toggle::Auto)
}

const DISKS: &str = "physical disks allocation";
const DATA: &str = "data allocation";
const METADATA: &str = "metadata allocation";
const SYSTEM: &str = "system allocation";
const COMMIT_STATS: &str = "commit stats";
const ERROR_STATS: &str = "error stats";

const fn btrfs<S>(base: ChartDef<S>) -> ChartDef<S> {
    ChartDef {
        type_id: "btrfs",
        family: "{}",
        ..base
    }
}

static SPACE: [ChartDef<Space>; 4] = [
    ChartDef {
        id: "disk_{}",
        context: "btrfs.disk",
        title: "BTRFS Physical Disk Allocation",
        units: "MiB",
        priority: 2400,
        switch: on_demand(DISKS),
        dims: &[
            dim("unallocated")
                .scale(1, MIB)
                .absolute(Space::unallocated),
            dim("data_free")
                .named("data free")
                .scale(1, MIB)
                .absolute(|s| s.data.disk_total.wrapping_sub(s.data.disk_used).into()),
            dim("data_used")
                .named("data used")
                .scale(1, MIB)
                .absolute(|s| s.data.disk_used.into()),
            dim("meta_free")
                .named("meta free")
                .scale(1, MIB)
                .absolute(|s| {
                    s.metadata
                        .disk_total
                        .wrapping_sub(s.metadata.disk_used)
                        .into()
                }),
            dim("meta_used")
                .named("meta used")
                .scale(1, MIB)
                .absolute(|s| s.metadata.disk_used.into()),
            dim("sys_free")
                .named("sys free")
                .scale(1, MIB)
                .absolute(|s| s.system.disk_total.wrapping_sub(s.system.disk_used).into()),
            dim("sys_used")
                .named("sys used")
                .scale(1, MIB)
                .absolute(|s| s.system.disk_used.into()),
        ],
        ..btrfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "data_{}",
        context: "btrfs.data",
        title: "BTRFS Data Allocation",
        units: "MiB",
        priority: 2401,
        switch: on_demand(DATA),
        dims: &[
            dim("free")
                .scale(1, MIB)
                .absolute(|s| s.data.total.wrapping_sub(s.data.used).into()),
            dim("used").scale(1, MIB).absolute(|s| s.data.used.into()),
        ],
        ..btrfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "metadata_{}",
        context: "btrfs.metadata",
        title: "BTRFS Metadata Allocation",
        units: "MiB",
        priority: 2402,
        switch: on_demand(METADATA),
        dims: &[
            dim("free").scale(1, MIB).absolute(|s| {
                let free = s.metadata.total.wrapping_sub(s.metadata.used);
                free.wrapping_sub(s.reserved).into()
            }),
            dim("used")
                .scale(1, MIB)
                .absolute(|s| s.metadata.used.into()),
            dim("reserved")
                .scale(1, MIB)
                .absolute(|s| s.reserved.into()),
        ],
        ..btrfs(ChartDef::STACKED)
    },
    ChartDef {
        id: "system_{}",
        context: "btrfs.system",
        title: "BTRFS System Allocation",
        units: "MiB",
        priority: 2403,
        switch: on_demand(SYSTEM),
        dims: &[
            dim("free")
                .scale(1, MIB)
                .absolute(|s| s.system.total.wrapping_sub(s.system.used).into()),
            dim("used").scale(1, MIB).absolute(|s| s.system.used.into()),
        ],
        ..btrfs(ChartDef::STACKED)
    },
];

static COMMITS: [ChartDef<Commits>; 3] = [
    ChartDef {
        id: "commits_{}",
        context: "btrfs.commits",
        title: "BTRFS Commits",
        units: "commits",
        priority: 2404,
        switch: on_demand(COMMIT_STATS),
        dims: &[dim("commits").absolute(|c| c.new.into())],
        ..btrfs(ChartDef::LINE)
    },
    ChartDef {
        id: "commits_perc_time_{}",
        context: "btrfs.commits_perc_time",
        title: "BTRFS Commits Time Share",
        units: "percentage",
        priority: 2405,
        switch: on_demand(COMMIT_STATS),
        dims: &[dim("commits")
            .scale(1, 100)
            .absolute(|c| c.percentage.into())],
        ..btrfs(ChartDef::LINE)
    },
    ChartDef {
        id: "commit_timings_{}",
        context: "btrfs.commit_timings",
        title: "BTRFS Commit Timings",
        units: "ms",
        priority: 2406,
        switch: on_demand(COMMIT_STATS),
        dims: &[
            dim("last").absolute(|c| c.last_ms.into()),
            dim("max").absolute(|c| c.max_ms.into()),
        ],
        ..btrfs(ChartDef::LINE)
    },
];

static ERRORS: [ChartDef<Errors>; 1] = [ChartDef {
    id: "device_errors_{}",
    context: "btrfs.device_errors",
    title: "BTRFS Device Errors",
    units: "errors",
    priority: 2407,
    switch: on_demand(ERROR_STATS),
    dims: &[
        dim("write_errs").absolute(|e| e[0].into()),
        dim("read_errs").absolute(|e| e[1].into()),
        dim("flush_errs").absolute(|e| e[2].into()),
        dim("corruption_errs").absolute(|e| e[3].into()),
        dim("generation_errs").absolute(|e| e[4].into()),
    ],
    ..btrfs(ChartDef::LINE)
}];

/// Which files are read.
#[derive(Clone, Copy)]
struct Wanted {
    disks: bool,
    data: bool,
    metadata: bool,
    system: bool,
    commits: bool,
    errors: bool,
}

fn value(path: &Path) -> io::Result<u64> {
    Ok(number(read_once(path)?.trim()))
}

/// The keys and values of the lines of a file.
fn pairs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(key, value)| (key, value.trim()))
}

fn read_errors(path: &Path, errors: &mut Errors) -> io::Result<()> {
    for (key, value) in pairs(&read_once(path)?) {
        let known = ERROR_KEYS.iter().zip(&mut *errors);
        if let Some((_, error)) = known.into_iter().find(|(name, _)| **name == key) {
            *error = number(value);
        }
    }
    Ok(())
}

fn read_disk_values(dir: &Path, group: &mut Group) -> io::Result<()> {
    group.disk_total = value(&dir.join("disk_total"))?;
    group.disk_used = value(&dir.join("disk_used"))?;
    Ok(())
}

fn read_values(dir: &Path, group: &mut Group) -> io::Result<()> {
    group.total = value(&dir.join("total_bytes"))?;
    group.used = value(&dir.join("bytes_used"))?;
    Ok(())
}

/// Reads what is wanted of `allocation`.
fn read_space(dir: &Path, wanted: Wanted, space: &mut Space) -> io::Result<()> {
    let [data, metadata, system] = ["data", "metadata", "system"].map(|kind| dir.join(kind));
    if wanted.disks {
        read_disk_values(&data, &mut space.data)?;
        read_disk_values(&metadata, &mut space.metadata)?;
        read_disk_values(&system, &mut space.system)?;
    }
    if wanted.data {
        read_values(&data, &mut space.data)?;
    }
    if wanted.metadata {
        read_values(&metadata, &mut space.metadata)?;
        space.reserved = value(&dir.join("global_rsv_size"))?;
    }
    if wanted.system {
        read_values(&system, &mut space.system)?;
    }
    Ok(())
}

/// The counters of `commit_stats` and what they were before.
#[derive(Default)]
struct CommitCounters {
    total: u64,
    total_ms: u64,
    sample: Commits,
}

impl CommitCounters {
    fn read(&mut self, path: &Path, update_every: u32) -> io::Result<()> {
        for (key, value) in pairs(&read_once(path)?) {
            let value = number(value);
            match key {
                "commits" => {
                    if self.total != 0 {
                        self.sample.new = value.wrapping_sub(self.total).cast_signed();
                    }
                    self.total = value;
                }
                "last_commit_ms" => self.sample.last_ms = value,
                "max_commit_ms" => self.sample.max_ms = value,
                "total_commit_ms" => {
                    if self.total_ms != 0 {
                        let delta = value.wrapping_sub(self.total_ms).cast_signed();
                        self.sample.percentage =
                            delta.saturating_mul(10) / i64::from(update_every.max(1));
                    }
                    self.total_ms = value;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

struct DeviceState {
    stats: PathBuf,
    errors: Errors,
    charts: Charts<Errors>,
}

impl Device for DeviceState {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

struct Pool {
    dir: PathBuf,
    label: String,
    space: Space,
    charts: Charts<Space>,
    /// None when the kernel has no statistics, or they could not be read once.
    commits: Option<(CommitCounters, Charts<Commits>)>,
    devices: Devices<i64, DeviceState>,
}

impl Device for Option<Pool> {
    fn gone(&mut self) {
        let Some(pool) = self else { return };
        pool.charts.obsolete();
        if let Some((_, charts)) = &mut pool.commits {
            charts.obsolete();
        }
        pool.devices.values_mut().for_each(Device::gone);
    }
}

struct Tables {
    space: Table<Space>,
    commits: Table<Commits>,
    errors: Table<Errors>,
}

/// The entries of a directory with their names, and whether they are directories or links.
fn entries(dir: &Path) -> io::Result<impl Iterator<Item = (String, fs::FileType)>> {
    Ok(fs::read_dir(dir)?.flatten().filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        Some((name, entry.file_type().ok()?))
    }))
}

impl Pool {
    /// None until all its files can be read.
    fn new(tables: &Tables, dir: PathBuf, uuid: &str, update_every: u32) -> Option<Self> {
        let label = read_once(&dir.join("label")).ok()?;
        let label = match label.trim() {
            "" => uuid,
            label => label,
        }
        .to_owned();
        let all = Wanted {
            disks: true,
            data: true,
            metadata: true,
            system: true,
            commits: true,
            errors: true,
        };
        let mut space = Space::default();
        read_space(&dir.join("allocation"), all, &mut space).ok()?;

        let whole = Instance::new(uuid)
            .name(&label)
            .family(&label)
            .label("filesystem_uuid", uuid)
            .label("filesystem_label", &label);
        let mut counters = CommitCounters::default();
        let commits = counters
            .read(&dir.join("commit_stats"), update_every)
            .ok()
            .map(|()| (counters, tables.commits.charts(whole.clone())));
        Some(Self {
            charts: tables.space.charts(whole),
            space,
            commits,
            devices: Devices::default(),
            label,
            dir,
        })
    }

    /// Looks at its disks and devices again.
    fn scan(&mut self, tables: &Tables, uuid: &str) {
        self.space.disks = entries(&self.dir.join("devices")).ok().map(|disks| {
            disks
                .filter(|(_, kind)| kind.is_symlink())
                .filter_map(|(name, _)| {
                    let size = value(&self.dir.join("devices").join(name).join("size"));
                    // in sectors of 512 bytes on every disk
                    size.ok().map(|sectors| sectors.wrapping_mul(512))
                })
                .fold(0, u64::wrapping_add)
        });

        let devinfo = self.dir.join("devinfo");
        let Self { devices, label, .. } = self;
        // when they cannot be listed, those there are stay
        let _: io::Result<()> = devices.scan(|devices| {
            for (name, kind) in entries(&devinfo)? {
                if !kind.is_dir() {
                    continue;
                }
                let id = signed(&name);
                let stats = devinfo.join(&name).join("error_stats");
                let mut errors = Errors::default();
                if read_errors(&stats, &mut errors).is_err() {
                    continue;
                }
                devices.visit(&id, || DeviceState {
                    charts: tables.errors.charts(
                        Instance::new(format!("dev{id}_{uuid}"))
                            .name(format!("dev{id}_{label}"))
                            .family(label.as_str())
                            .label("device_id", id.to_string())
                            .label("filesystem_uuid", uuid)
                            .label("filesystem_label", label.as_str()),
                    ),
                    stats,
                    errors,
                });
            }
            Ok(())
        });
    }

    /// False when a file could not be read, so it must be looked at again.
    fn collect(&mut self, cx: &Cx<'_>, wanted: Wanted) -> bool {
        if read_space(&self.dir.join("allocation"), wanted, &mut self.space).is_err() {
            return false;
        }
        if wanted.commits
            && let Some((counters, charts)) = &mut self.commits
        {
            let path = self.dir.join("commit_stats");
            if counters.read(&path, cx.tick.update_every).is_ok() {
                charts.update(cx, &counters.sample);
            } else {
                charts.obsolete();
                self.commits = None;
            }
        }
        let mut all_read = true;
        if wanted.errors {
            for device in self.devices.values_mut() {
                if read_errors(&device.stats, &mut device.errors).is_ok() {
                    device.charts.update(cx, &device.errors);
                } else {
                    all_read = false;
                }
            }
        }
        self.charts.update(cx, &self.space);
        all_read
    }
}

struct Btrfs {
    path: PathBuf,
    tables: Tables,
    wanted: Wanted,
    seconds: u32,
    every: Every,
    pools: Devices<String, Option<Pool>>,
    logged: bool,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("path to monitor", "/sys/fs/btrfs");
    let options = env.options();
    let seconds = options.seconds("check for btrfs changes every", 60);
    let seconds = u32::try_from(seconds.max(0)).unwrap_or(u32::MAX);
    let tables = Tables {
        space: env.table(&SPACE),
        commits: env.table(&COMMITS),
        errors: env.table(&ERRORS),
    };
    // the tables have registered them
    let on = |name| options.toggle(name, Toggle::Auto) != Toggle::No;
    Ok(Box::new(Btrfs {
        wanted: Wanted {
            disks: on(DISKS),
            data: on(DATA),
            metadata: on(METADATA),
            system: on(SYSTEM),
            commits: on(COMMIT_STATS),
            errors: on(ERROR_STATS),
        },
        path,
        tables,
        seconds,
        every: Every::new(seconds),
        pools: Devices::default(),
        logged: false,
    }))
}

impl Btrfs {
    fn scan(&mut self, update_every: u32) -> io::Result<()> {
        let Self {
            path,
            tables,
            pools,
            ..
        } = self;
        pools.scan(|pools| {
            for (uuid, kind) in entries(path)? {
                if !kind.is_dir() || uuid == "features" {
                    continue;
                }
                let pool = pools.visit(uuid.as_str(), || None);
                if pool.is_none() {
                    *pool = Pool::new(tables, path.join(&uuid), &uuid, update_every);
                }
                if let Some(pool) = pool {
                    pool.scan(tables, &uuid);
                }
            }
            Ok(())
        })
    }
}

impl Module for Btrfs {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.every.due(&cx.tick) {
            match self.scan(cx.tick.update_every) {
                Ok(()) => self.logged = false,
                Err(error) => {
                    if !std::mem::replace(&mut self.logged, true) {
                        tracing::info!("{}: {error}", self.path.display());
                    }
                }
            }
        }
        let mut again = false;
        for pool in self.pools.values_mut().flatten() {
            again |= !pool.collect(cx, self.wanted);
        }
        if again {
            self.every = Every::new(self.seconds);
        }
        Ok(())
    }
}
