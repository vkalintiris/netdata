// SPDX-License-Identifier: GPL-3.0-or-later
//! Space and inodes of the mounted filesystems (`diskspace.plugin`). Mount points that are slow to answer are read on a
//! thread of their own, less often.

mod function;
mod probe;
#[cfg(test)]
mod tests;
mod zfs;

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

pub(crate) use function::{HELP, Source};
pub use function::{MountPoint, MountPointsTable};

use crate::{
    ChartDef, Charts, Clock, Cx, Env, Factor, Failure, Instance, Module, ModuleDef, Reading,
    Section, Setup, Start, Table, Toggle, Value, dim,
    mountinfo::{self, Mount},
};

use probe::{Filesystems, Kernel, Prober, Sizes};
use zfs::Zfs;

pub(crate) const MODULE: ModuleDef = ModuleDef {
    name: "diskspace",
    job: "diskspace",
    plugin: "diskspace.plugin",
    module: "",
    switch_section: "plugins",
    enabled: true,
    own_section: "plugin:proc:diskspace",
    thread: "P[diskspace]",
    start: Start::Module(start),
};

const EXCLUDED_PATHS: &str = "/dev /dev/shm /proc/* /sys/* /var/run/user/* /run/lock /run/user/* /snap/* /var/lib/docker/* /var/lib/containers/storage/* /run/credentials/* /run/containerd/* /rpool /rpool/*";
const EXCLUDED_FILESYSTEMS: &str = "*gvfs *gluster* *s3fs *ipfs *davfs2 *httpfs *sshfs *gdfs *moosefs fusectl autofs cgroup cgroup2 hugetlbfs devtmpfs fuse.lxcfs";
const EXCLUDED_INODE_FILESYSTEMS: &str = "msdosfs msdos vfat overlayfs aufs* *unionfs";

/// A mount point whose first answers take longer than this, per second of the interval, is slow.
const SLOW: Duration = Duration::from_millis(10);
/// And this long is waited for any answer.
const PATIENCE: Duration = Duration::from_secs(1);
const SLOW_UPDATE_EVERY: u32 = 5;

/// The values of one mount point. A part is None when its chart is switched off.
#[derive(Clone, Copy, Default)]
struct Usage {
    block_size: i32,
    /// Available, used and reserved for root.
    space: Option<(u64, u64, u64)>,
    inodes: Option<(u64, u64, u64)>,
}

fn part(of: Option<(u64, u64, u64)>, get: fn((u64, u64, u64)) -> u64) -> Value {
    Value::or_absent(of.map(get))
}

const GIB: i32 = 1024 * 1024 * 1024;

const fn blocks(
    id: &'static str,
    name: &'static str,
    get: fn(&Usage) -> Value,
) -> crate::Dim<Usage> {
    crate::Dim {
        multiplier: Factor::Of(|u| u.block_size),
        ..dim(id).named(name).scale(1, GIB).absolute(get)
    }
}

const CHART: ChartDef<Usage> = ChartDef {
    id: "{}",
    family: "{}",
    ..ChartDef::STACKED
};

static CHARTS: [ChartDef<Usage>; 2] = [
    ChartDef {
        type_id: "disk_space",
        context: "disk.space",
        title: "Disk Space Usage",
        units: "GiB",
        priority: 2023,
        dims: &[
            blocks("avail", "", |u| part(u.space, |s| s.0)),
            blocks("used", "", |u| part(u.space, |s| s.1)),
            blocks("reserved_for_root", "reserved for root", |u| {
                part(u.space, |s| s.2)
            }),
        ],
        ..CHART
    },
    ChartDef {
        type_id: "disk_inodes",
        context: "disk.inodes",
        title: "Disk Files (inodes) Usage",
        units: "inodes",
        priority: 2024,
        dims: &[
            dim("avail").absolute(|u: &Usage| part(u.inodes, |i| i.0)),
            dim("used").absolute(|u: &Usage| part(u.inodes, |i| i.1)),
            dim("reserved_for_root")
                .named("reserved for root")
                .absolute(|u: &Usage| part(u.inodes, |i| i.2)),
        ],
        ..CHART
    },
];

/// The dimensions of a row of the Function.
const READINGS: [(&str, &str); 6] = [
    ("disk.space", "avail"),
    ("disk.space", "used"),
    ("disk.space", "reserved_for_root"),
    ("disk.inodes", "avail"),
    ("disk.inodes", "used"),
    ("disk.inodes", "reserved_for_root"),
];

struct Config {
    options: Section,
    paths: SimplePattern,
    filesystems: SimplePattern,
    inode_filesystems: SimplePattern,
    space: Toggle,
    inodes: Toggle,
    remove_charts: bool,
    check_every: Duration,
    update_every: u32,
}

impl Config {
    fn read(env: &Env) -> (Self, Zfs) {
        let options = env.options();
        let section = options.name().to_owned();
        // the option of the paths was in the section of the disks, where its words matched prefixes
        let old = (
            "plugin:proc:/proc/diskstats",
            "exclude space metrics on paths",
        );
        let name = "exclude space metrics on paths";
        let moved =
            env.setup.options.exists(old.0, old.1) && !env.setup.options.exists(&section, name);
        options.moved_from(old.0, old.1, name);

        let pattern = |name: &str, default: &str, mode| {
            let list = options.text(name, default);
            SimplePattern::new(list, Separators::Whitespace, mode, true)
        };
        let mode = if moved {
            PrefixMode::Prefix
        } else {
            PrefixMode::Exact
        };
        let paths = pattern(name, EXCLUDED_PATHS, mode);
        let filesystems = pattern(
            "exclude space metrics on filesystems",
            EXCLUDED_FILESYSTEMS,
            PrefixMode::Exact,
        );
        let inode_filesystems = pattern(
            "exclude inode metrics on filesystems",
            EXCLUDED_INODE_FILESYSTEMS,
            PrefixMode::Exact,
        );
        let zfs_datasets = pattern("exclude zfs datasets on paths", "!*", PrefixMode::Exact);

        let remove_charts = options.boolean("remove charts of unmounted disks", true);
        let host = env.setup.update_every;
        let update_every = options.interval("update every", host, host);
        let check = options.seconds("check for new mount points every", 15);
        let heuristic = options.boolean("zfs datasets heuristic", true);
        let space = options.toggle("space usage for all disks", Toggle::Auto);
        let inodes = options.toggle("inodes usage for all disks", Toggle::Auto);
        let config = Self {
            options,
            paths,
            filesystems,
            inode_filesystems,
            space,
            inodes,
            remove_charts,
            check_every: Duration::from_secs(u64::try_from(check).unwrap_or(0))
                .max(Duration::from_secs(update_every.into())),
            update_every,
        };
        (config, Zfs::new(heuristic, zfs_datasets, env.setup.in_lxc))
    }
}

/// What is kept for one mount point, by both threads.
struct Entry {
    space: Toggle,
    inodes: Toggle,
    /// It is read by the slow thread.
    slow: bool,
    /// A chart of it was made.
    collected: bool,
    /// Unmounted: nothing may be made any more.
    gone: bool,
    published: bool,
    error_shown: bool,
    /// The interval of its charts.
    update_every: u32,
    filesystem: String,
    root: String,
    charts: Charts<Usage>,
}

type Shared = Arc<Mutex<Entry>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What both threads use.
struct Both {
    setup: Arc<Setup>,
    zfs: Mutex<Zfs>,
    /// The slow mount points of the last pass.
    slow: Mutex<Vec<(Mount, Shared)>>,
}

impl Both {
    /// Charts what was read. False when it is a ZFS dataset that is left out.
    fn render(&self, cx: &Cx<'_>, entry: &mut Entry, m: &Mount, sizes: &Sizes) -> bool {
        let capacity = sizes.blocks.saturating_mul(sizes.block_size);
        if lock(&self.zfs).excluded(cx.tick.uptime, m, capacity) {
            return false;
        }
        if entry.gone {
            return true;
        }
        // as cephfs, which does not count inodes
        if entry.inodes == Toggle::Auto && sizes.files_available == u64::MAX {
            entry.inodes = Toggle::No;
        }
        let space = (
            sizes.available,
            sizes.blocks.abs_diff(sizes.free),
            sizes.free.saturating_sub(sizes.available),
        );
        let inodes = (
            sizes.files_available,
            sizes.files.saturating_sub(sizes.files_free),
            sizes.files_free.saturating_sub(sizes.files_available),
        );
        let usage = Usage {
            block_size: i32::try_from(sizes.block_size).unwrap_or(i32::MAX),
            space: (entry.space != Toggle::No).then_some(space),
            inodes: (entry.inodes != Toggle::No).then_some(inodes),
        };
        if usage.space.is_none() && usage.inodes.is_none() {
            return true;
        }
        // a chart is made again when the mount point moves to the other thread
        if entry.update_every != cx.tick.update_every {
            entry.charts.obsolete();
            entry.update_every = cx.tick.update_every;
            entry.published = false;
        }
        entry.charts.update(cx, &usage);
        entry.collected = true;
        if !std::mem::replace(&mut entry.published, true) {
            let readings: [Reading; 6] =
                READINGS.map(|(context, dimension)| entry.charts.reading(context, dimension));
            self.setup.shared.mount_points.put(
                &m.point,
                Source {
                    mount_point: m.point.clone(),
                    filesystem: entry.filesystem.clone(),
                    root: entry.root.clone(),
                    readings,
                },
            );
        }
        true
    }

    fn report(&self, entry: &mut Entry, m: &Mount, error: &std::io::Error) {
        if !std::mem::replace(&mut entry.error_shown, true) {
            tracing::error!(
                "cannot statvfs() mount point '{}' (filesystem '{}', root '{}'): {error}",
                m.path.display(),
                m.filesystem,
                m.root
            );
        }
    }
}

struct Diskspace {
    config: Config,
    both: Arc<Both>,
    env: Env,
    table: Table<Usage>,
    prober: Prober,
    mounts: Vec<Mount>,
    read_at: Option<Duration>,
    /// By mount point.
    known: IndexMap<String, (Shared, bool)>,
}

impl Diskspace {
    fn new(
        env: &Env,
        filesystems: Arc<dyn Filesystems>,
        patience: Duration,
    ) -> Result<(Self, Slow), Failure> {
        let (config, zfs) = Config::read(env);
        // without it there is nothing to do
        let mounts = mountinfo::read(env).map_err(Failure::disable)?;
        let both = Arc::new(Both {
            setup: env.setup.clone(),
            zfs: Mutex::new(zfs),
            slow: Mutex::default(),
        });
        let slow = Slow {
            both: both.clone(),
            prober: Prober::new(filesystems.clone(), patience),
        };
        let main = Self {
            config,
            both,
            env: env.clone(),
            table: env.table(&CHARTS),
            prober: Prober::new(filesystems, patience),
            mounts,
            read_at: None,
            known: IndexMap::new(),
        };
        Ok((main, slow))
    }

    /// Decides what a new mount point gets, and whether it is slow.
    fn entry(&mut self, m: &Mount) -> Entry {
        let config = &self.config;
        let (mut space, mut inodes) = (config.space, config.inodes);
        if config.paths.matches(&m.point) || config.filesystems.matches(&m.filesystem) {
            (space, inodes) = (Toggle::No, Toggle::No);
        }
        if config.inode_filesystems.matches(&m.filesystem) {
            inodes = Toggle::No;
        }
        let mut slow = false;
        // not before it is wanted: some paths must not be touched
        if space != Toggle::No || inodes != Toggle::No {
            match self.prober.call(&m.path, |fs, path| fs.is_dir(path)) {
                None => slow = true,
                Some((result, elapsed)) => {
                    // many bind mounts are files that never get a chart, as each network namespace of a container
                    let problem = match result {
                        Ok(true) => None,
                        Ok(false) => Some("is not a directory".to_owned()),
                        Err(error) => Some(format!("cannot be read: {error}")),
                    };
                    if let Some(problem) = problem {
                        if !m.bind {
                            tracing::error!(
                                "mount point '{}' (filesystem '{}', root '{}') {problem}",
                                m.path.display(),
                                m.filesystem,
                                m.root
                            );
                        }
                        (space, inodes) = (Toggle::No, Toggle::No);
                    }
                    slow = elapsed > SLOW * config.update_every;
                }
            }
        }
        let own = Section::new(
            self.env.setup.options.clone(),
            format!("{}:{}", config.options.name(), m.point),
        )
        .only_if_set();
        let instance = Instance::new(m.id.clone())
            .family(m.point.clone())
            .label("mount_point", m.point.clone())
            .label("filesystem", m.filesystem.clone())
            .label("mount_root", m.root.clone());
        Entry {
            space: own.toggle("space usage", space),
            inodes: own.toggle("inodes usage", inodes),
            slow,
            collected: false,
            gone: false,
            published: false,
            error_shown: false,
            update_every: 0,
            filesystem: m.filesystem.clone(),
            root: m.root.clone(),
            charts: self.table.charts(instance),
        }
    }

    /// True when the mount point is collected, here or by the slow thread.
    fn mount(&mut self, cx: &Cx<'_>, m: &Mount, slow: &mut Vec<(Mount, Shared)>) -> bool {
        let shared = match self.known.get_mut(&m.point) {
            Some((shared, seen)) => {
                *seen = true;
                shared.clone()
            }
            None => {
                let shared = Arc::new(Mutex::new(self.entry(m)));
                self.known.insert(m.point.clone(), (shared.clone(), true));
                shared
            }
        };
        let entry = lock(&shared);
        let off = entry.space == Toggle::No && entry.inodes == Toggle::No;
        // read-only filesystems are full from the start; the slow thread charts them nevertheless
        let read_only = !entry.slow
            && m.read_only
            && !m.protected
            && !entry.collected
            && entry.space != Toggle::Yes
            && entry.inodes != Toggle::Yes;
        let skip = off || read_only || lock(&self.both.zfs).known_excluded(cx.tick.uptime, m);
        if entry.slow {
            slow.push((m.clone(), shared.clone()));
            return !skip;
        }
        if skip {
            return false;
        }
        // the slow thread may not wait for this answer
        drop(entry);
        let answer = self.prober.call(&m.path, |fs, path| fs.sizes(path));
        let mut entry = lock(&shared);
        let Some((result, elapsed)) = answer else {
            entry.slow = true;
            return true;
        };
        let sizes = match result {
            Ok(sizes) => sizes,
            Err(error) => {
                self.both.report(&mut entry, m, &error);
                return true;
            }
        };
        entry.slow = elapsed > SLOW * self.config.update_every;
        entry.error_shown = false;
        self.both.render(cx, &mut entry, m, &sizes)
    }
}

impl Module for Diskspace {
    fn every(&self) -> u32 {
        self.config.update_every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let now = cx.tick.uptime;
        let due = |at: Duration| now.saturating_sub(at) >= self.config.check_every;
        if self.read_at.is_none_or(due) {
            // the first read was at the start
            if self.read_at.is_some() {
                self.mounts = mountinfo::read(&self.env).unwrap_or_default();
            }
            self.read_at = Some(now);
        }

        self.known.values_mut().for_each(|(_, seen)| *seen = false);
        let mounts = std::mem::take(&mut self.mounts);
        let mut slow = Vec::new();
        // a filesystem that is mounted twice is charted once: a bind mount only when the other one is not
        let mut collected = HashSet::new();
        for bind in [false, true] {
            for m in mounts.iter().filter(|m| m.bind == bind && !m.dummy) {
                // the mounts of `ProtectHome` and `ProtectSystem` of systemd
                let protected = m.read_only && m.protected && m.root == m.point;
                if protected || (bind && collected.contains(&(m.major, m.minor))) {
                    continue;
                }
                if self.mount(cx, m, &mut slow) {
                    collected.insert((m.major, m.minor));
                }
            }
        }
        self.mounts = mounts;
        *lock(&self.both.slow) = slow;

        if self.config.remove_charts {
            let setup = &self.both.setup;
            self.known.retain(|point, (shared, seen)| {
                if !*seen {
                    let mut entry = lock(shared);
                    entry.gone = true;
                    entry.charts.obsolete();
                    setup.shared.mount_points.remove(point);
                }
                *seen
            });
        }
        Ok(())
    }
}

/// The part of the thread of the slow mount points.
struct Slow {
    both: Arc<Both>,
    prober: Prober,
}

impl Slow {
    fn pass(&mut self, cx: &Cx<'_>) {
        let mounts = lock(&self.both.slow).clone();
        for (m, shared) in mounts {
            let Some((result, _)) = self.prober.call(&m.path, |fs, path| fs.sizes(path)) else {
                continue;
            };
            let mut entry = lock(&shared);
            match result {
                Ok(sizes) => {
                    entry.error_shown = false;
                    self.both.render(cx, &mut entry, &m, &sizes);
                }
                Err(error) => self.both.report(&mut entry, &m, &error),
            }
        }
    }
}

/// A pass that takes longer than the interval stretches it to half more, in steps of the slow interval.
fn stretched(every: u32, taken: Duration) -> u32 {
    if taken <= Duration::from_secs(every.into()) {
        return every;
    }
    let seconds = u32::try_from(taken.as_secs()).unwrap_or(u32::MAX / 2);
    (seconds.saturating_mul(3) / 2).next_multiple_of(SLOW_UPDATE_EVERY)
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let (main, mut slow) = Diskspace::new(env, Arc::new(Kernel), PATIENCE)?;
    let mut every = main.config.update_every.max(SLOW_UPDATE_EVERY);
    env.spawn("P[diskspace slow]", move |worker| {
        let mut clock = Clock::new(every);
        while let Some(tick) = worker.next(&mut clock) {
            let started = Instant::now();
            worker.work(tick, |cx| slow.pass(cx));
            let next = stretched(every, started.elapsed());
            if next != every {
                every = next;
                clock = Clock::new(every);
            }
        }
    });
    Ok(Box::new(main))
}
