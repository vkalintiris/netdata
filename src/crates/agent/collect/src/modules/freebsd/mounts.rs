// SPDX-License-Identifier: GPL-3.0-or-later
//! Space and inodes of the mounted file systems: what FreeBSD does with them in its own way. The rest is in
//! [`common::mounts`](crate::modules::common::mounts).

use std::{io, sync::Arc, time::Duration};

use nd_sys::freebsd::disks::{Mount, mounts};
use nd_text::SimplePattern;

use super::freebsd_module;
use crate::modules::common::mounts::{
    INODES_AVAILABLE, INODES_CHART, INODES_USED, Mounts, PATIENCE, Rules, SPACE_CHART,
};
use crate::modules::common::probe::{Filesystems, Kernel, Sizes};
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, Table, Toggle};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // waiting for a mount point must not delay the other modules
    thread: "P[freebsd getmntinfo]",
    ..freebsd_module("getmntinfo", "getmntinfo", Start::Module(start))
};

const EXCLUDED_PATHS: &str = "/proc/*";
const EXCLUDED_FILESYSTEMS: &str = "autofs procfs subfs devfs none";

static CHARTS: [ChartDef<Sizes>; 2] = [
    ChartDef {
        switch: Switch::OnDemand("space usage for all disks", Toggle::Auto),
        device_option: "space usage",
        ..SPACE_CHART
    },
    ChartDef {
        switch: Switch::OnDemand("inodes usage for all disks", Toggle::Auto),
        device_option: "inodes usage",
        dims: &[INODES_AVAILABLE, INODES_USED],
        ..INODES_CHART
    },
];

struct Config {
    new_points: bool,
    paths: SimplePattern,
    filesystems: SimplePattern,
}

impl Rules for Config {
    const CALL: &'static str = "statvfs";

    fn table(&self, env: &Env, all: &Table<Sizes>, mount: &Mount) -> Table<Sizes> {
        let point = mount.point.to_string_lossy();
        let own = env.options().device(&point);
        let default = self.new_points
            && !self.paths.matches(point.as_ref())
            && !self.filesystems.matches(&mount.filesystem);
        if own.toggle("enabled", default.into()) != Toggle::No {
            all.for_device(&own)
        } else {
            all.all_off()
        }
    }

    fn full_by_design(&self, mount: &Mount) -> bool {
        mount.read_only
    }
}

fn module(
    env: &Env,
    filesystems: Arc<dyn Filesystems>,
    patience: Duration,
    list: fn() -> io::Result<Vec<Mount>>,
) -> Mounts<Config> {
    let options = env.options();
    let pattern = |name: &str, default: &str| {
        let text = options.text(name, default);
        SimplePattern::words(text)
    };
    let new_points = options.toggle("enable new mount points detected at runtime", Toggle::Auto);
    let config = Config {
        new_points: new_points != Toggle::No,
        paths: pattern("exclude space metrics on paths", EXCLUDED_PATHS),
        filesystems: pattern("exclude space metrics on filesystems", EXCLUDED_FILESYSTEMS),
    };
    Mounts::new(env, config, env.table(&CHARTS), filesystems, patience, list)
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    Ok(Box::new(module(env, Arc::new(Kernel), PATIENCE, mounts)))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    use super::*;
    use crate::Rig;

    static HANGS: AtomicBool = AtomicBool::new(true);
    static ASKED_THE_DEAD: AtomicUsize = AtomicUsize::new(0);

    /// `/dead` answers only when the test says so.
    struct Fake;

    impl Filesystems for Fake {
        fn is_dir(&self, _: &Path) -> io::Result<bool> {
            Ok(true)
        }
        fn sizes(&self, path: &Path) -> io::Result<Sizes> {
            let is_dead = path == Path::new("/dead");
            if is_dead {
                ASKED_THE_DEAD.fetch_add(1, Relaxed);
            }
            while is_dead && HANGS.load(Relaxed) {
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
            root: false,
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
            let patience = Duration::from_millis(10);
            Ok(Box::new(module(env, Arc::new(Fake), patience, list)))
        };
        let mut rig = Rig::start_with(&MODULE, Path::new(""), [], start).unwrap();
        rig.collect().unwrap();
        for point in ["/", "/full"] {
            rig.pass_until_charted(&format!("disk_inodes.{point}"));
        }
        rig.after(1).unwrap();
        assert!(ASKED_THE_DEAD.load(Relaxed) <= 1, "one call at a time");
        let charts = rig.recorder.charts();
        // which of them has an answer first is open
        let mut ids: Vec<&str> = charts.keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "disk_inodes./",
                "disk_inodes./full",
                "disk_space./",
                "disk_space./full"
            ]
        );
        let full = &charts["disk_space./full"];
        assert_eq!(full.value("avail"), Some(0));
        assert_eq!(full.value("used"), Some(930));
        assert_eq!(full.value("reserved_for_root"), Some(70));
        assert_eq!(full.dimension("avail").unwrap().multiplier, 4096);
        assert_eq!(full.label("filesystem"), Some("ufs"));

        HANGS.store(false, Relaxed);
        rig.pass_until_charted("disk_space./dead");
    }
}
