// SPDX-License-Identifier: GPL-3.0-or-later
//! Space and inodes of the mounted filesystems (`diskspace.plugin`). Mount points that are slow to answer are read on a
//! thread of their own, less often.

mod function;
#[cfg(test)]
mod tests;
mod zfs;

use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use indexmap::IndexMap;
use nd_base::lock;
use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

pub use function::MountPointsTable;
pub(crate) use function::{HELP, Source};

use super::mountinfo::{self, Mount};
use crate::{
    ChartDef, Charts, Clock, Cx, Env, Factor, Failure, Instance, Module, ModuleDef, Reading,
    Section, Setup, Start, Table, Toggle, Value, dim,
};

use crate::modules::common::probe::{Call, Filesystems, Kernel, MAX_HELPERS, Prober, Sizes, Wait};
use zfs::Zfs;

pub(crate) const MODULE: ModuleDef = ModuleDef {
    name: "diskspace",
    job: "diskspace",
    plugin: "diskspace.plugin",
    module: "",
    master_switch: None,
    switch_section: "plugins",
    enabled: true,
    patience: 0,
    own_section: "plugin:proc:diskspace",
    thread: "P[diskspace]",
    start: Start::Module(start),
    on_end: Some(|shared| shared.mount_points.clear()),
};

const EXCLUDED_PATHS: &str = "/dev /dev/shm /proc/* /sys/* /var/run/user/* /run/lock /run/user/* /snap/* /var/lib/docker/* /var/lib/containers/storage/* /run/credentials/* /run/containerd/* /rpool /rpool/*";
const EXCLUDED_FILESYSTEMS: &str = "*gvfs *gluster* *s3fs *ipfs *davfs2 *httpfs *sshfs *gdfs *moosefs fusectl autofs cgroup cgroup2 hugetlbfs devtmpfs fuse.lxcfs";
const EXCLUDED_INODE_FILESYSTEMS: &str = "msdosfs msdos vfat overlayfs aufs* *unionfs";

/// A mount point with two answers in a row that take longer than this, per second of the interval, is slow.
const SLOW: Duration = Duration::from_millis(10);
/// And this long is waited for an answer. A later one is used by the slow thread when it comes.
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
        (
            config,
            Zfs::new(heuristic, zfs_datasets, env.setup.shared.in_lxc),
        )
    }
}

/// A call that was not answered in time.
enum Question {
    Directory(Call<bool>),
    Sizes(Call<Sizes>),
}

struct Pending {
    /// Of the mount that was asked: the answer says nothing about a later one at the same place.
    mount: u32,
    question: Question,
}

/// What is kept for one mount point, by both threads.
struct Entry {
    space: Toggle,
    inodes: Toggle,
    pace: Pace,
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
    /// The number of the mount that is there now.
    mount: u32,
    /// There is never a second call beside it.
    pending: Option<Pending>,
    late_shown: bool,
    /// The options of this mount point alone.
    own: Section,
}

/// How fast a mount point answers.
#[derive(Default)]
struct Pace {
    /// It is read by the slow thread, until it is mounted again.
    slow: bool,
    was_long: bool,
}

impl Pace {
    /// One long answer says little: the whole host may have been busy.
    fn answered(&mut self, taken: Duration, limit: Duration) {
        let is_long = taken > limit;
        self.slow |= is_long && self.was_long;
        self.was_long = is_long;
    }
}

impl Entry {
    fn off(&self) -> bool {
        self.space == Toggle::No && self.inodes == Toggle::No
    }

    /// The answer about whether it is a directory. Only those are charted.
    fn directory(&mut self, m: &Mount, result: std::io::Result<bool>) {
        let problem = match result {
            Ok(true) => return,
            Ok(false) => "is not a directory".to_owned(),
            Err(error) => format!("cannot be read: {error}"),
        };
        // many bind mounts are files that never get a chart, as each network namespace of a container
        if !m.bind {
            tracing::error!(
                "mount point '{}' (filesystem '{}', root '{}') {problem}",
                m.path.display(),
                m.filesystem,
                m.root
            );
        }
        self.space = self.own.toggle("space usage", Toggle::No);
        self.inodes = self.own.toggle("inodes usage", Toggle::No);
    }

    /// Keeps a call that is still running.
    fn late(&mut self, m: &Mount, question: Question) {
        self.pace.slow = true;
        self.pending = Some(Pending {
            mount: m.number,
            question,
        });
        if !std::mem::replace(&mut self.late_shown, true) {
            tracing::error!(
                "mount point '{}' (filesystem '{}', root '{}') is slow to answer; it is charted when it does",
                m.path.display(),
                m.filesystem,
                m.root
            );
        }
    }
}

type Shared = Arc<Mutex<Entry>>;

/// What a pass does with a mount point.
enum Plan {
    /// It is not collected.
    Not,
    /// The slow thread collects it.
    Elsewhere,
    Ask(Shared),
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

    /// What the filesystem said. False when it is a ZFS dataset that is left out.
    fn answered(
        &self,
        cx: &Cx<'_>,
        entry: &mut Entry,
        m: &Mount,
        result: std::io::Result<Sizes>,
    ) -> bool {
        match result {
            Ok(sizes) => {
                entry.error_shown = false;
                self.render(cx, entry, m, &sizes)
            }
            Err(error) => {
                self.report(entry, m, &error);
                true
            }
        }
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
    prober: Arc<Prober<dyn Filesystems>>,
    patience: Duration,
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
        let stop = env.stop().clone();
        let prober = Arc::new(Prober::new(filesystems, stop, MAX_HELPERS));
        let slow = Slow {
            both: both.clone(),
            prober: prober.clone(),
            patience,
        };
        let main = Self {
            config,
            both,
            env: env.clone(),
            table: env.table(&CHARTS),
            prober,
            patience,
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
        // not before it is wanted: some paths must not be touched
        let wanted = space != Toggle::No || inodes != Toggle::No;
        let mut entry = Entry {
            space: own.toggle("space usage", space),
            inodes: own.toggle("inodes usage", inodes),
            pace: Pace::default(),
            collected: false,
            gone: false,
            published: false,
            error_shown: false,
            update_every: 0,
            filesystem: m.filesystem.clone(),
            root: m.root.clone(),
            charts: self.table.charts(instance),
            mount: m.number,
            pending: None,
            late_shown: false,
            own,
        };
        let call = wanted
            .then(|| self.prober.call(&m.path, |fs, path| fs.is_dir(path)))
            .flatten();
        match call.map(|call| call.wait(Instant::now() + self.patience)) {
            Some(Wait::Done(result, taken)) => {
                entry.directory(m, result);
                entry.pace.answered(taken, SLOW * self.config.update_every);
            }
            Some(Wait::Late(call)) => entry.late(m, Question::Directory(call)),
            Some(Wait::Unasked) | None => {}
        }
        entry
    }

    /// Whether the mount point is asked for its sizes now.
    fn plan(&mut self, cx: &Cx<'_>, m: &Mount, slow: &mut Vec<(Mount, Shared)>) -> Plan {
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
        let mut entry = lock(&shared);
        entry.mount = m.number;
        let off = entry.off();
        // read-only filesystems are full from the start; the slow thread charts them nevertheless
        let read_only = !entry.pace.slow
            && m.read_only
            && !m.protected
            && !entry.collected
            && entry.space != Toggle::Yes
            && entry.inodes != Toggle::Yes;
        let skip = off || read_only || lock(&self.both.zfs).known_excluded(cx.tick.uptime, m);
        if entry.pace.slow {
            slow.push((m.clone(), shared.clone()));
            return if skip { Plan::Not } else { Plan::Elsewhere };
        }
        drop(entry);
        if skip { Plan::Not } else { Plan::Ask(shared) }
    }

    /// Takes the answer of a mount point that was asked. True when it is collected, here or by the slow thread.
    fn take(&self, cx: &Cx<'_>, m: &Mount, shared: &Shared, answer: Wait<Sizes>) -> bool {
        let mut entry = lock(shared);
        match answer {
            Wait::Done(result, taken) => {
                if result.is_ok() {
                    entry.pace.answered(taken, SLOW * self.config.update_every);
                }
                self.both.answered(cx, &mut entry, m, result)
            }
            Wait::Late(call) => {
                entry.late(m, Question::Sizes(call));
                true
            }
            Wait::Unasked => true,
        }
    }

    /// Asks and charts the mount points that are not slow, and lists the others.
    fn pass(&mut self, cx: &Cx<'_>, mounts: &[Mount]) -> Vec<(Mount, Shared)> {
        let mut slow = Vec::new();
        // a filesystem that is mounted twice is charted once: a bind mount only when the other one is not
        let mut collected = HashSet::new();
        for bind in [false, true] {
            let mut left: Vec<&Mount> = mounts
                .iter()
                .filter(|m| m.bind == bind && !m.dummy)
                // the mounts of `ProtectHome` and `ProtectSystem` of systemd
                .filter(|m| !(m.read_only && m.protected && m.root == m.point))
                .collect();
            while !left.is_empty() {
                // the bind mounts of a filesystem take turns: whether the next one is wanted depends on this one
                let mut devices = HashSet::new();
                let mut later = Vec::new();
                let mut asked = Vec::new();
                for m in left {
                    let device = (m.major, m.minor);
                    if bind && collected.contains(&device) {
                        continue;
                    }
                    if bind && !devices.insert(device) {
                        later.push(m);
                        continue;
                    }
                    match self.plan(cx, m, &mut slow) {
                        Plan::Not => {}
                        Plan::Elsewhere => {
                            collected.insert(device);
                        }
                        Plan::Ask(shared) => asked.push((m, shared)),
                    }
                }
                let paths = asked.iter().map(|(m, _)| m.path.clone()).collect();
                let answers = self
                    .prober
                    .call_all(paths, |fs, path| fs.sizes(path), self.patience);
                for ((m, shared), answer) in asked.into_iter().zip(answers) {
                    if self.take(cx, m, &shared, answer) {
                        collected.insert((m.major, m.minor));
                    }
                }
                left = later;
            }
        }
        slow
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
        let slow = self.pass(cx, &mounts);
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
    prober: Arc<Prober<dyn Filesystems>>,
    patience: Duration,
}

impl Slow {
    fn ask(&self, m: &Mount) -> Option<Question> {
        let call = self.prober.call(&m.path, |fs, path| fs.sizes(path));
        call.map(Question::Sizes)
    }

    /// Asks every mount point that has no call running, and waits for those together. An answer to an earlier call is
    /// taken when it is there.
    fn pass(&mut self, cx: &Cx<'_>) {
        let mounts = lock(&self.both.slow).clone();
        let mut asked = Vec::new();
        for (m, shared) in mounts {
            let mut entry = lock(&shared);
            let now = entry.mount;
            let earlier = entry.pending.take().filter(|p| p.mount == now);
            let question = match earlier {
                Some(pending) => Some((pending.question, true)),
                None if m.number == now && !entry.off() => self.ask(&m).map(|q| (q, false)),
                None => None,
            };
            drop(entry);
            if let Some((question, earlier)) = question {
                asked.push((m, shared, question, earlier));
            }
        }

        let started = Instant::now();
        let until = started + self.patience;
        for (m, shared, question, earlier) in asked {
            let until = if earlier { started } else { until };
            match question {
                Question::Directory(call) => {
                    let answer = call.wait(until);
                    let mut entry = lock(&shared);
                    match answer {
                        // the next pass asks for the sizes
                        Wait::Done(result, _) if entry.mount == m.number => {
                            entry.directory(&m, result);
                        }
                        Wait::Late(call) => entry.late(&m, Question::Directory(call)),
                        Wait::Done(..) | Wait::Unasked => {}
                    }
                }
                Question::Sizes(call) => {
                    let answer = call.wait(until);
                    let mut entry = lock(&shared);
                    match answer {
                        Wait::Done(result, taken) if entry.mount == m.number => {
                            let slow = taken > self.patience;
                            entry.late_shown &= slow;
                            self.both.answered(cx, &mut entry, &m, result);
                            // one that is this slow is asked at once, or it would be charted only at every other turn
                            if earlier && slow && !entry.gone && !entry.off() {
                                entry.pending = self.ask(&m).map(|question| Pending {
                                    mount: m.number,
                                    question,
                                });
                            }
                        }
                        Wait::Late(call) => entry.late(&m, Question::Sizes(call)),
                        Wait::Done(..) | Wait::Unasked => {}
                    }
                }
            }
        }
    }
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let (main, mut slow) = Diskspace::new(env, Arc::new(Kernel), PATIENCE)?;
    let every = main.config.update_every.max(SLOW_UPDATE_EVERY);
    env.spawn("P[diskspace slow]", move |worker| {
        let mut clock = Clock::new(every);
        while let Some(tick) = worker.next(&mut clock) {
            worker.work(tick, |cx| slow.pass(cx));
        }
    });
    Ok(Box::new(main))
}
