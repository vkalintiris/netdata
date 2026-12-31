// SPDX-License-Identifier: GPL-3.0-or-later
//! How long reads, writes, opens and syncs of ext4, XFS, NFS, ZFS and Btrfs take. The programs run where the kernel enters and
//! leaves the function of the file system that does this work. Before Linux 5.10 the reads of Btrfs stay 0 with legacy programs, as in C.

mod kernel;

use std::{fs, path::PathBuf};

use nd_plugin::{
    ChartDef, ChartType, Cx, DynChart, DynTable, Env, Every, Failure, Instance, Module,
};

use super::histogram::{self, BUCKETS, Histogram};
use crate::{
    Shared,
    core::{FILESYSTEMS, Filesystem},
};

/// Read, write, open and sync; the map of a file system has one histogram for each, in this order.
const OPERATIONS: usize = 4;
type Counts = [Histogram; OPERATIONS];

/// The mount table is read once in this many samples.
const SAMPLES_BETWEEN_LOOKS: u32 = 5;
/// Priority of the first chart; each file system takes [`OPERATIONS`] of them, in the order in which they were first loaded.
const PRIORITY: i32 = 2160;

/// The templates of all charts; the instance fills in the rest.
static CHART: ChartDef<()> = ChartDef {
    type_id: "filesystem",
    id: "{}",
    context: "filesystem.{}",
    family: "{}",
    title: "{}",
    units: "calls/s",
    kind: ChartType::Stacked,
    ..ChartDef::LINE
};

/// The programs of one file system. Dropping it takes them out of the kernel.
trait Counting {
    fn counts(&mut self) -> Result<Counts, Failure>;
}

/// Where the programs come from: the kernel, or a test.
trait Loader {
    fn load(&mut self, filesystem: &'static Filesystem) -> Result<Box<dyn Counting>, Failure>;
    /// Programs were loaded after all modules had started.
    fn after_late_load(&mut self) {}
}

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let loader = kernel::Kernel::new(env);
    let mounts = ["/proc/self/mountinfo", "/proc/1/mountinfo"].map(|path| env.host_path(path));
    let running = Running::new(env, Box::new(loader), mounts.into())?;
    Ok(Box::new(running))
}

enum State {
    /// The user does not want it.
    Off,
    NotMounted,
    /// The kernel refused the programs: not tried again.
    Refused,
    Loaded {
        counting: Box<dyn Counting>,
        charts: Box<[DynChart; OPERATIONS]>,
    },
}

struct Slot {
    filesystem: &'static Filesystem,
    state: State,
    /// Of its first chart; kept when it is unmounted and mounted again.
    priority: Option<i32>,
}

struct Running {
    every: u32,
    look: Every,
    loader: Box<dyn Loader>,
    /// The first that can be read is the mount table.
    mounts: Vec<PathBuf>,
    table: DynTable,
    slots: Vec<Slot>,
    next_priority: i32,
}

impl Running {
    fn new(
        env: &Env<Shared>,
        loader: Box<dyn Loader>,
        mounts: Vec<PathBuf>,
    ) -> Result<Self, Failure> {
        let settings = &env.shared().module("filesystem")?.settings;
        let slot = |filesystem: &'static Filesystem| {
            let option = format!("{}dist", filesystem.name);
            let is_wanted = settings.own.get_bool("filesystem", &option, true);
            Slot {
                filesystem,
                state: if is_wanted {
                    State::NotMounted
                } else {
                    State::Off
                },
                priority: None,
            }
        };
        let mut running = Self {
            every: settings.every,
            look: Every::new(settings.every.saturating_mul(SAMPLES_BETWEEN_LOOKS)),
            loader,
            mounts,
            table: env.dynamic(&CHART),
            slots: FILESYSTEMS.iter().map(slot).collect(),
            next_priority: PRIORITY,
        };
        running.follow_mounts();
        let is_loaded = |slot: &Slot| matches!(slot.state, State::Loaded { .. });
        if !running.slots.iter().any(is_loaded) {
            return Err(Failure::disable(
                "cannot monitor any of the file systems that are mounted here",
            ));
        }
        Ok(running)
    }

    /// Loads the programs of file systems that are mounted now, and takes out those of file systems that are not. A module
    /// of the kernel that is removed takes the programs at its functions with it, and they would not come back by themselves.
    ///
    /// True when it tried to load any.
    fn follow_mounts(&mut self) -> bool {
        let mut has_tried = false;
        let mut tables = self.mounts.iter();
        // without a mount table nothing is known, so nothing changes
        let Some(mounts) = tables.find_map(|path| fs::read_to_string(path).ok()) else {
            return false;
        };
        for slot in &mut self.slots {
            let is_mounted = is_mounted(&mounts, slot.filesystem.name);
            match &mut slot.state {
                State::NotMounted if is_mounted => {}
                State::Loaded { charts, .. } if !is_mounted => {
                    charts.iter_mut().for_each(DynChart::obsolete);
                    slot.state = State::NotMounted;
                    continue;
                }
                _ => continue,
            }
            let name = slot.filesystem.name;
            has_tried = true;
            slot.state = match self.loader.load(slot.filesystem) {
                Ok(counting) => {
                    let priority = *slot.priority.get_or_insert_with(|| {
                        let priority = self.next_priority;
                        self.next_priority += OPERATIONS as i32;
                        priority
                    });
                    State::Loaded {
                        counting,
                        charts: Box::new(charts(&self.table, name, priority)),
                    }
                }
                Err(Failure::Disable(why) | Failure::Skip(why)) => {
                    tracing::warn!("no latency of {name}: {why}");
                    State::Refused
                }
                Err(Failure::End(_)) => State::Refused,
            };
        }
        has_tried
    }
}

/// The type of each mount stands after ` - `. NFS has two.
fn is_mounted(mountinfo: &str, filesystem: &str) -> bool {
    let mut types = mountinfo.lines().filter_map(|line| {
        let (_, rest) = line.split_once(" - ")?;
        rest.split_whitespace().next()
    });
    types.any(|kind| kind == filesystem || (filesystem == "nfs" && kind == "nfs4"))
}

/// The charts of one file system, in the order of the histograms.
fn charts(table: &DynTable, name: &str, priority: i32) -> [DynChart; OPERATIONS] {
    // NFS has no function that syncs a file; its programs time the one that asks for attributes
    let last = if name == "nfs" { "attribute" } else { "sync" };
    let chart = |operation: &str, context: &str, at: i32| {
        let instance = Instance::new(format!("{name}_{operation}_latency"))
            .family(format!("{name}_latency"))
            .title(format!("{name} latency for each {operation} request."))
            .context(context)
            .priority(priority + at);
        table.chart(instance)
    };
    [
        chart("read", "read_latency", 0),
        chart("write", "write_latency", 1),
        chart("open", "open_latency", 2),
        // the context of the last one is named after the file system
        chart(last, &format!("{name}_latency"), 3),
    ]
}

/// The map has the histograms one after another.
fn histograms(numbers: &[[u64; 1]]) -> Counts {
    let mut counts = [[0; BUCKETS]; OPERATIONS];
    for (count, [number]) in counts.iter_mut().flatten().zip(numbers) {
        *count = *number;
    }
    counts
}

impl Module for Running {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.look.due(&cx.tick) && self.follow_mounts() {
            self.loader.after_late_load();
        }
        let mut result = Ok(());
        for slot in &mut self.slots {
            let State::Loaded { counting, charts } = &mut slot.state else {
                continue;
            };
            match counting.counts() {
                Ok(counts) => {
                    for (chart, counts) in charts.iter_mut().zip(&counts) {
                        histogram::update(chart, cx, counts);
                    }
                }
                // the others are still read
                Err(error) => result = Err(error),
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use nd_config::Config;
    use nd_plugin::Rig;

    use super::*;
    use crate::{
        config::Settings,
        test_host::{TestHost, settings},
    };

    /// What the kernel does in a test.
    #[derive(Default)]
    struct Fake {
        counts: Counts,
        refused: Vec<&'static str>,
        /// Every attempt to load.
        loads: Vec<&'static str>,
        unloads: Vec<&'static str>,
    }

    #[derive(Clone, Default)]
    struct Fakes(Rc<RefCell<Fake>>);

    struct Programs(Fakes, &'static str);

    impl Loader for Fakes {
        fn load(&mut self, fs: &'static Filesystem) -> Result<Box<dyn Counting>, Failure> {
            let mut fake = self.0.borrow_mut();
            fake.loads.push(fs.name);
            if fake.refused.contains(&fs.name) {
                return Err(Failure::disable("no"));
            }
            Ok(Box::new(Programs(self.clone(), fs.name)))
        }
    }

    impl Counting for Programs {
        fn counts(&mut self) -> Result<Counts, Failure> {
            Ok(self.0.0.borrow().counts)
        }
    }

    impl Drop for Programs {
        fn drop(&mut self) {
            self.0.0.borrow_mut().unloads.push(self.1);
        }
    }

    fn mountinfo(types: &[&str]) -> String {
        let line = |kind: &&str| format!("1 0 8:1 / /m/{kind} rw shared:1 - {kind} dev rw\n");
        types.iter().map(line).collect()
    }

    /// Stands for a module that did not start.
    struct Nothing;

    impl Module for Nothing {
        fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
            Ok(())
        }
    }

    /// The rig, whether the module started, and the mount table that it reads.
    fn rig(settings: Settings, fake: &Fakes, mounts: &[&str]) -> (Rig, bool, PathBuf) {
        let directory = tempfile::tempdir().unwrap().keep();
        let file = directory.join("mountinfo");
        fs::write(&file, mountinfo(mounts)).unwrap();
        let host = TestHost::new("filesystem", settings, "");
        let tables = vec![directory.join("none"), file.clone()];
        let loader = Box::new(fake.clone());
        let mut has_started = false;
        let rig = host.rig(|env| {
            Ok(match Running::new(env, loader, tables) {
                Ok(running) => {
                    has_started = true;
                    Box::new(running)
                }
                Err(_) => Box::new(Nothing),
            })
        });
        (rig, has_started, file)
    }

    #[test]
    fn mounted_ones_have_charts() {
        let fake = Fakes::default();
        fake.0.borrow_mut().counts[0][1] = 7;
        fake.0.borrow_mut().counts[3][23] = 9;
        let (mut rig, ..) = rig(settings(), &fake, &["ext4", "nfs4", "tmpfs"]);
        rig.collect().unwrap();
        let chart = rig.recorder.chart("filesystem.ext4_read_latency").unwrap();
        assert_eq!(chart.context, "filesystem.read_latency");
        assert_eq!((&*chart.family, chart.priority), ("ext4_latency", 2160));
        assert_eq!(chart.title, "ext4 latency for each read request.");
        assert_eq!(chart.dimensions.len(), BUCKETS);
        assert_eq!(chart.value("1us->2us"), Some(7));
        let chart = rig
            .recorder
            .chart("filesystem.nfs_attribute_latency")
            .unwrap();
        assert_eq!(chart.context, "filesystem.nfs_latency");
        assert_eq!(chart.title, "nfs latency for each attribute request.");
        assert_eq!((chart.priority, chart.value("4s->+Inf")), (2167, Some(9)));
        assert!(rig.recorder.chart("filesystem.xfs_read_latency").is_none());
    }

    #[test]
    fn mounts_are_followed_and_a_refusal_is_final() {
        let fake = Fakes::default();
        fake.0.borrow_mut().refused = vec!["xfs"];
        let (mut rig, _, file) = rig(settings(), &fake, &["ext4", "xfs"]);
        rig.collect().unwrap();
        fs::write(&file, mountinfo(&["xfs"])).unwrap();
        rig.after(100).unwrap();
        assert_eq!(fake.0.borrow().unloads, ["ext4"]);
        assert!(
            rig.recorder
                .chart("filesystem.ext4_sync_latency")
                .unwrap()
                .obsolete
        );
        fs::write(&file, mountinfo(&["ext4", "xfs", "btrfs"])).unwrap();
        rig.after(100).unwrap();
        assert_eq!(fake.0.borrow().loads, ["ext4", "xfs", "ext4", "btrfs"]);
        let chart = |id: &str| rig.recorder.chart(id).unwrap();
        assert_eq!(chart("filesystem.ext4_sync_latency").priority, 2163);
        assert!(!chart("filesystem.ext4_sync_latency").obsolete);
        assert_eq!(chart("filesystem.btrfs_read_latency").priority, 2164);
    }

    #[test]
    fn switched_off_or_nothing_to_watch() {
        let own = Config::new();
        own.set("filesystem", "ext4dist", "no");
        let fake = Fakes::default();
        let settings_off = Settings { own, ..settings() };
        assert!(!rig(settings_off, &fake, &["ext4"]).1);
        assert!(fake.0.borrow().loads.is_empty());
        assert!(!rig(settings(), &fake, &["tmpfs"]).1);
    }
}
