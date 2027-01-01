// SPDX-License-Identifier: GPL-3.0-or-later
//! Space and inodes of the mounted file systems: what macOS does with them in its own way. The rest is in
//! [`common::mounts`](crate::modules::common::mounts).
//!
//! The volumes of one APFS container share its space, so `/` counts what all of them use, as `df` does. Its used inodes are
//! those of the system volume alone.

use std::{io, sync::Arc, time::Duration};

use nd_sys::macos::mounts::{Mount, mounts};
use nd_text::SimplePattern;

use super::macos_module;
use crate::modules::common::mounts::{
    INODES_AVAILABLE, INODES_CHART, INODES_USED, Mounts, PATIENCE, Rules, SPACE_CHART,
};
use crate::modules::common::probe::{Filesystems, Kernel, Sizes};
use crate::{ChartDef, Env, Failure, Module, ModuleDef, Start, Switch, Table, Value, dim};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // the switches of the charts are where C has them
    own_section: "plugin:macos:sysctl",
    // waiting for a mount point must not delay the other modules
    thread: "P[macos mounts]",
    ..macos_module("iokit", "mounts", "iokit", Start::Module(start))
};

const EXCLUDED_PATHS: &str = "/System/Volumes/* /private/var/folders/* /Volumes/Recovery";
const EXCLUDED_FILESYSTEMS: [&str; 5] = ["autofs", "procfs", "subfs", "devfs", "none"];

static CHARTS: [ChartDef<Sizes>; 2] = [
    ChartDef {
        switch: Switch::YesNo("space usage for all disks", true),
        ..SPACE_CHART
    },
    ChartDef {
        switch: Switch::YesNo("inodes usage for all disks", true),
        dims: &[
            INODES_AVAILABLE,
            INODES_USED,
            // C has the dimension and never gives it a value
            dim("reserved_for_root")
                .named("reserved for root")
                .absolute(|_: &Sizes| Value::Gap),
        ],
        ..INODES_CHART
    },
];

struct Config {
    excluded_paths: SimplePattern,
}

impl Rules for Config {
    const CALL: &'static str = "statfs";

    fn table(&self, _: &Env, all: &Table<Sizes>, mount: &Mount) -> Table<Sizes> {
        let excluded = EXCLUDED_FILESYSTEMS.contains(&mount.filesystem.as_str())
            || self
                .excluded_paths
                .matches(mount.point.to_string_lossy().as_ref());
        if excluded { all.all_off() } else { all.clone() }
    }

    // the system volume at `/` is read-only, and its numbers are those of its container
    fn full_by_design(&self, mount: &Mount) -> bool {
        mount.read_only && !mount.root
    }

    fn has_values(&self, sizes: &Sizes) -> bool {
        sizes.blocks != 0
    }
}

fn module(
    env: &Env,
    filesystems: Arc<dyn Filesystems>,
    patience: Duration,
    list: fn() -> io::Result<Vec<Mount>>,
) -> Result<Box<dyn Module>, Failure> {
    let table = env.table(&CHARTS);
    let paths = env
        .section("plugin:macos:iokit")
        .text("exclude mountpoints by path", EXCLUDED_PATHS);
    if table.is_all_off() {
        return Err(Failure::disable("all its charts are switched off"));
    }
    let config = Config {
        excluded_paths: SimplePattern::words(paths),
    };
    Ok(Box::new(Mounts::new(
        env,
        config,
        table,
        filesystems,
        patience,
        list,
    )))
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    module(env, Arc::new(Kernel), PATIENCE, mounts)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    use super::*;
    use crate::Rig;

    static HANGS: AtomicBool = AtomicBool::new(true);
    static ASKED_THE_DEAD: AtomicUsize = AtomicUsize::new(0);
    static DETACHED: AtomicBool = AtomicBool::new(false);

    /// `/Volumes/dead` answers only when the test says so.
    struct Fake;

    impl Filesystems for Fake {
        fn is_dir(&self, _: &Path) -> io::Result<bool> {
            Ok(true)
        }
        fn sizes(&self, path: &Path) -> io::Result<Sizes> {
            let is_dead = path == Path::new("/Volumes/dead");
            if is_dead {
                ASKED_THE_DEAD.fetch_add(1, Relaxed);
            }
            while is_dead && HANGS.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let empty = path == Path::new("/Volumes/empty");
            Ok(Sizes {
                block_size: 4096,
                blocks: if empty { 0 } else { 1000 },
                free: 70,
                available: 50,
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
            root: point == "/",
        }
    }

    fn list() -> io::Result<Vec<Mount>> {
        let mut all = vec![
            mount("/Volumes/dead", "nfs", false),
            mount("/", "apfs", true),
            mount("/dev", "devfs", false),
            mount("/System/Volumes/Data", "apfs", false),
            mount("/Volumes/installer", "hfs", true),
            mount("/Volumes/empty", "apfs", false),
        ];
        if !DETACHED.load(Relaxed) {
            all.push(mount("/Volumes/stick", "exfat", false));
        }
        Ok(all)
    }

    #[test]
    fn mounts_are_charted_as_c_does_and_come_and_go() {
        let start = |env: &Env| module(env, Arc::new(Fake), Duration::from_millis(10), list);
        let mut rig = Rig::start_with(&MODULE, Path::new(""), [], start).unwrap();
        rig.collect().unwrap();
        for point in ["/", "/Volumes/stick"] {
            rig.pass_until_charted(&format!("disk_inodes.{point}"));
        }
        rig.after(1).unwrap();
        assert!(ASKED_THE_DEAD.load(Relaxed) <= 1, "one call at a time");
        let charts = rig.recorder.charts();
        let ids: Vec<&str> = charts.keys().map(String::as_str).collect();
        assert_eq!(
            ids,
            [
                "disk_space./",
                "disk_inodes./",
                "disk_space./Volumes/stick",
                "disk_inodes./Volumes/stick"
            ]
        );
        let space = &charts["disk_space./"];
        assert_eq!(space.value("avail"), Some(50));
        assert_eq!(space.value("used"), Some(930));
        assert_eq!(space.value("reserved_for_root"), Some(20));
        assert_eq!(space.dimension("avail").unwrap().multiplier, 4096);
        assert_eq!(space.label("mount_point"), Some("/"));
        assert_eq!(space.label("filesystem"), Some("apfs"));
        let inodes = &charts["disk_inodes./"];
        assert_eq!(inodes.value("used"), Some(60));
        assert!(inodes.dimension("reserved_for_root").is_some());
        assert_eq!(inodes.value("reserved_for_root"), None);

        DETACHED.store(true, Relaxed);
        HANGS.store(false, Relaxed);
        rig.pass_until_charted("disk_space./Volumes/dead");
        assert!(
            rig.recorder
                .chart("disk_space./Volumes/stick")
                .unwrap()
                .obsolete
        );
    }

    #[test]
    fn the_kernel_lists_the_root_and_says_its_sizes() {
        let all = mounts().unwrap();
        let root = all.iter().find(|mount| mount.root).unwrap();
        assert_eq!(root.point, Path::new("/"));
        assert!(Kernel.sizes(&root.point).unwrap().blocks > 0);
    }
}
