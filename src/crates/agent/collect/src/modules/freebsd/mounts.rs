// SPDX-License-Identifier: GPL-3.0-or-later
//! Space and inodes of the mounted file systems.
//!
//! The list of the mounts comes from the kernel without a question to any of them. Its sizes are old ones, so each mount
//! point is asked with `statvfs`. On a network file system whose server is gone that call does not return: a helper
//! thread makes it, and only its own mount point has no values meanwhile.

use std::{
    collections::HashSet,
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use nd_sys::freebsd::disks::{Mount, mounts};
use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

use super::freebsd_module;
use crate::modules::common::probe::{
    Ask, Call, Filesystems, Kernel, MAX_HELPERS, Prober, Sizes, Wait,
};
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Env, Factor, Failure, Instance, Module, ModuleDef,
    Start, Switch, Table, Toggle, Value, dim,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // waiting for a mount point must not delay the other modules
    thread: "P[freebsd getmntinfo]",
    ..freebsd_module("getmntinfo", "getmntinfo", Start::Module(start))
};

const EXCLUDED_PATHS: &str = "/proc/*";
const EXCLUDED_FILESYSTEMS: &str = "autofs procfs subfs devfs none";
/// How long an answer is waited for. A later one is used when it comes.
const PATIENCE: Duration = Duration::from_secs(1);
const GIB: i32 = 1024 * 1024 * 1024;

/// The free numbers of a file system that is fuller than users may make it are below zero, as `df` shows them.
fn not_below_zero(number: u64) -> u64 {
    u64::try_from(number.cast_signed()).unwrap_or(0)
}

fn block_size(s: &Sizes) -> i32 {
    i32::try_from(s.block_size).unwrap_or(i32::MAX)
}

const fn blocks(
    id: &'static str,
    name: &'static str,
    get: fn(&Sizes) -> Value,
) -> crate::Dim<Sizes> {
    crate::Dim {
        multiplier: Factor::Of(block_size),
        ..dim(id).named(name).scale(1, GIB).absolute(get)
    }
}

static CHARTS: [ChartDef<Sizes>; 2] = [
    ChartDef {
        type_id: "disk_space",
        id: "{}",
        context: "disk.space",
        family: "used space",
        title: "Disk Space Usage",
        units: "GiB",
        priority: 2023,
        switch: Switch::OnDemand("space usage for all disks", Toggle::Auto),
        device_option: "space usage",
        dims: &[
            blocks("avail", "", |s| not_below_zero(s.available).into()),
            blocks("used", "", |s| s.blocks.saturating_sub(s.free).into()),
            blocks("reserved_for_root", "reserved for root", |s| {
                s.free.saturating_sub(not_below_zero(s.available)).into()
            }),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "disk_inodes",
        id: "{}",
        context: "disk.inodes",
        family: "used inodes",
        title: "Disk Files (inodes) Usage",
        units: "inodes",
        priority: 2024,
        switch: Switch::OnDemand("inodes usage for all disks", Toggle::Auto),
        device_option: "inodes usage",
        dims: &[
            dim("avail").absolute(|s: &Sizes| not_below_zero(s.files_free).into()),
            dim("used")
                .absolute(|s: &Sizes| s.files.saturating_sub(not_below_zero(s.files_free)).into()),
        ],
        ..ChartDef::STACKED
    },
];

struct Point {
    table: Table<Sizes>,
    charts: Charts<Sizes>,
    /// The type of the file system and its block size, which the charts have in labels and factors.
    made_for: Option<(String, u64)>,
    /// A call that was not answered in time. There is never a second one beside it.
    pending: Option<Call<Sizes>>,
    error_shown: bool,
    late_shown: bool,
}

impl Device for Point {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl Point {
    fn show(&mut self, cx: &Cx<'_>, mount: &Mount, sizes: &Sizes) {
        let made_for = (mount.filesystem.clone(), sizes.block_size);
        if self.made_for.as_ref() != Some(&made_for) {
            self.charts.obsolete();
            self.charts = self.table.charts(instance(mount));
            self.made_for = Some(made_for);
        }
        self.charts.update(cx, sizes);
    }

    fn answered(&mut self, cx: &Cx<'_>, mount: &Mount, answer: Wait<Sizes>) {
        match answer {
            Wait::Done(Ok(sizes), _) => {
                self.error_shown = false;
                self.show(cx, mount, &sizes);
            }
            Wait::Done(Err(error), _) => {
                if !std::mem::replace(&mut self.error_shown, true) {
                    let point = mount.point.display();
                    tracing::error!("cannot statvfs() mount point '{point}': {error}");
                }
            }
            Wait::Late(call) => {
                self.pending = Some(call);
                if !std::mem::replace(&mut self.late_shown, true) {
                    let point = mount.point.display();
                    tracing::error!(
                        "mount point '{point}' is slow to answer; it is charted when it does"
                    );
                }
            }
            Wait::Unasked => {}
        }
    }
}

fn instance(mount: &Mount) -> Instance {
    let point = mount.point.to_string_lossy();
    Instance::new(point.as_ref())
        .label("mount_point", point.as_ref())
        .label("filesystem", &mount.filesystem)
}

struct Config {
    new_points: bool,
    paths: SimplePattern,
    filesystems: SimplePattern,
}

struct Mounts {
    env: Env,
    config: Config,
    table: Table<Sizes>,
    points: Devices<PathBuf, Point>,
    prober: Prober,
    patience: Duration,
    list: fn() -> io::Result<Vec<Mount>>,
}

impl Mounts {
    fn new(
        env: &Env,
        filesystems: Arc<dyn Filesystems>,
        patience: Duration,
        list: fn() -> io::Result<Vec<Mount>>,
    ) -> Self {
        let options = env.options();
        let pattern = |name: &str, default: &str| {
            let text = options.text(name, default);
            SimplePattern::new(text, Separators::Whitespace, PrefixMode::Exact, true)
        };
        let new_points =
            options.toggle("enable new mount points detected at runtime", Toggle::Auto);
        Self {
            config: Config {
                new_points: new_points != Toggle::No,
                paths: pattern("exclude space metrics on paths", EXCLUDED_PATHS),
                filesystems: pattern("exclude space metrics on filesystems", EXCLUDED_FILESYSTEMS),
            },
            table: env.table(&CHARTS),
            points: Devices::default(),
            prober: Prober::new(filesystems, env.stop().clone(), MAX_HELPERS),
            patience,
            list,
            env: env.clone(),
        }
    }
}

/// What is mounted over something hides it: the last mount of each point.
fn visible(mut all: Vec<Mount>) -> Vec<Mount> {
    let mut seen = HashSet::new();
    all.reverse();
    all.retain(|mount| seen.insert(mount.point.clone()));
    all.reverse();
    all
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(Mounts::new(
        env,
        Arc::new(Kernel),
        PATIENCE,
        mounts,
    )))
}

impl Module for Mounts {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mounted = visible((self.list)()?);
        let Self {
            env,
            config,
            table,
            points,
            prober,
            patience,
            ..
        } = self;
        points.scan(|scan| {
            for mount in &mounted {
                let new = || {
                    let point = mount.point.to_string_lossy();
                    let own = env.options().device(&point);
                    let default = config.new_points
                        && !config.paths.matches(point.as_ref())
                        && !config.filesystems.matches(&mount.filesystem);
                    let enabled = own.toggle("enabled", default.into()) != Toggle::No;
                    let table = if enabled {
                        table.for_device(&own)
                    } else {
                        table.all_off()
                    };
                    Point {
                        charts: table.charts(instance(mount)),
                        table,
                        made_for: None,
                        pending: None,
                        error_shown: false,
                        late_shown: false,
                    }
                };
                let point = scan.visit(&mount.point, new);
                if point.table.is_all_off() {
                    continue;
                }
                let answer = match point.pending.take() {
                    Some(call) => call.wait(Instant::now()),
                    // a file system that is read only from the start is full by design
                    None if mount.read_only && point.made_for.is_none() => continue,
                    None => {
                        let ask: Ask<Sizes> = |fs, path| fs.sizes(path);
                        match prober.call(&mount.point, ask) {
                            Some(call) => call.wait(Instant::now() + *patience),
                            None => Wait::Unasked,
                        }
                    }
                };
                point.answered(cx, mount, answer);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    use super::*;
    use crate::Rig;

    static HANGS: AtomicBool = AtomicBool::new(true);

    /// `/dead` answers only when the test says so.
    struct Fake;

    impl Filesystems for Fake {
        fn is_dir(&self, _: &Path) -> io::Result<bool> {
            Ok(true)
        }
        fn sizes(&self, path: &Path) -> io::Result<Sizes> {
            while path == Path::new("/dead") && HANGS.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let over_full = (-10i64).cast_unsigned();
            Ok(Sizes {
                block_size: 4096,
                blocks: 1000,
                free: 70,
                available: if path == Path::new("/full") {
                    over_full
                } else {
                    50
                },
                files: 100,
                files_free: 40,
                files_available: 40,
            })
        }
    }

    fn mount(point: &str, filesystem: &str, read_only: bool) -> Mount {
        Mount {
            point: point.into(),
            filesystem: filesystem.to_owned(),
            read_only,
        }
    }

    fn list() -> io::Result<Vec<Mount>> {
        Ok(vec![
            mount("/dead", "nfs", false),
            mount("/", "zfs", false),
            mount("/full", "ufs", false),
            mount("/dev", "devfs", false),
            mount("/cd", "cd9660", true),
        ])
    }

    #[test]
    fn a_mount_point_that_hangs_delays_no_other() {
        let start = |env: &Env| -> Result<Box<dyn Module>, Failure> {
            let patience = Duration::from_millis(100);
            Ok(Box::new(Mounts::new(env, Arc::new(Fake), patience, list)))
        };
        let mut rig = Rig::start_with(&MODULE, Path::new(""), [], start).unwrap();
        rig.collect().unwrap();
        let charts = rig.recorder.charts();
        let ids: Vec<&str> = charts.keys().map(String::as_str).collect();
        assert_eq!(
            ids,
            [
                "disk_space./",
                "disk_inodes./",
                "disk_space./full",
                "disk_inodes./full"
            ]
        );
        let full = &charts["disk_space./full"];
        assert_eq!(full.value("avail"), Some(0));
        assert_eq!(full.value("used"), Some(930));
        assert_eq!(full.value("reserved_for_root"), Some(70));
        assert_eq!(full.dimension("avail").unwrap().multiplier, 4096);
        assert_eq!(full.label("filesystem"), Some("ufs"));

        let began = Instant::now();
        rig.after(1).unwrap();
        assert!(began.elapsed() < Duration::from_millis(100));

        HANGS.store(false, Relaxed);
        std::thread::sleep(Duration::from_millis(50));
        rig.after(1).unwrap();
        assert!(rig.recorder.chart("disk_space./dead").is_some());
    }

    #[test]
    fn the_last_mount_of_a_point_is_seen() {
        let all = vec![
            mount("/a", "ufs", false),
            mount("/", "zfs", false),
            mount("/a", "tmpfs", false),
        ];
        let types: Vec<String> = visible(all).into_iter().map(|m| m.filesystem).collect();
        assert_eq!(types, ["zfs", "tmpfs"]);
    }
}
