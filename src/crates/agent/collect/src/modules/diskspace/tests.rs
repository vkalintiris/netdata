// SPDX-License-Identifier: GPL-3.0-or-later
//! Over a `mountinfo` made here, with filesystems that answer as told, or not at all.

use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    sync::{Arc, Condvar},
};

use tempfile::TempDir;

use super::*;
use crate::{MemoryOptions, Recorder, Tick, functions::MountPointsTable};

#[derive(Default)]
struct Fake {
    sizes: Mutex<HashMap<String, Sizes>>,
    /// These do not answer until they are taken out.
    hanging: Mutex<HashSet<String>>,
    released: Condvar,
}

impl Fake {
    fn wait(&self, path: &Path) {
        let path = path.to_string_lossy().into_owned();
        let hanging = lock(&self.hanging);
        drop(self.released.wait_while(hanging, |h| h.contains(&path)));
    }
    fn hang(&self, path: &str, hangs: bool) {
        let mut hanging = lock(&self.hanging);
        if hangs {
            hanging.insert(path.into());
        } else {
            hanging.remove(path);
        }
        drop(hanging);
        self.released.notify_all();
    }
    fn set(&self, path: &str, sizes: Sizes) {
        lock(&self.sizes).insert(path.into(), sizes);
    }
}

impl Filesystems for Fake {
    fn is_dir(&self, path: &Path) -> io::Result<bool> {
        self.wait(path);
        Ok(!path.ends_with("file"))
    }
    fn sizes(&self, path: &Path) -> io::Result<Sizes> {
        self.wait(path);
        let sizes = lock(&self.sizes);
        let found = sizes.get(&*path.to_string_lossy()).copied();
        found.ok_or_else(|| io::ErrorKind::NotFound.into())
    }
}

/// 100 blocks, 40 free, 30 of them for everybody.
const SIZES: Sizes = Sizes {
    block_size: 4096,
    blocks: 100,
    free: 40,
    available: 30,
    files: 50,
    files_free: 20,
    files_available: 10,
};

/// `(device, root, point, options, filesystem, source)`.
type Line = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

const ROOT: Line = ("8:1", "/", "/", "rw", "ext4", "/dev/sda1");

struct Host {
    dir: TempDir,
    fake: Arc<Fake>,
    recorder: Arc<Recorder>,
    main: Diskspace,
    slow: Slow,
    tick: Tick,
}

fn mountinfo_of(lines: &[Line]) -> String {
    let line = |(at, (device, root, point, options, filesystem, source)): (usize, &Line)| {
        format!("{at} 0 {device} {root} {point} {options} - {filesystem} {source} rw\n")
    };
    lines.iter().enumerate().map(line).collect()
}

fn host<'a>(
    lines: &[Line],
    options: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
) -> Host {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("proc/self")).unwrap();
    fs::write(dir.path().join("proc/self/mountinfo"), mountinfo_of(lines)).unwrap();
    let fake = Arc::new(Fake::default());
    for line in lines {
        fake.set(line.2, SIZES);
    }
    let setup = Setup::with_lxc(MemoryOptions::new(options), dir.path().into(), 1, false);
    let env = setup.env(&MODULE);
    let patience = Duration::from_millis(200);
    let (main, slow) = Diskspace::new(&env, fake.clone(), patience).unwrap();
    Host {
        dir,
        fake,
        recorder: Recorder::new(),
        main,
        slow,
        tick: Tick {
            now: 1_700_000_000_000_000,
            uptime: Duration::from_secs(1000),
            elapsed: Duration::ZERO,
            update_every: 1,
        },
    }
}

impl Host {
    fn after(&mut self, seconds: u64) {
        self.tick.uptime += Duration::from_secs(seconds);
        self.tick.now += seconds * 1_000_000;
        let cx = Cx {
            sink: &*self.recorder,
            tick: self.tick,
        };
        self.main.collect(&cx).unwrap();
    }
    fn slow_pass(&mut self) {
        let tick = Tick {
            update_every: SLOW_UPDATE_EVERY,
            ..self.tick
        };
        self.slow.pass(&Cx {
            sink: &*self.recorder,
            tick,
        });
    }
    fn mounts(&self, lines: &[Line]) {
        let path = self.dir.path().join("proc/self/mountinfo");
        fs::write(path, mountinfo_of(lines)).unwrap();
    }
    fn live(&self) -> Vec<String> {
        self.recorder.live()
    }
}

#[test]
fn space_and_inodes() {
    let lines = [
        ROOT,
        ("0:30", "/", "/proc", "rw", "proc", "proc"),
        ("0:31", "/", "/dev/shm", "rw", "tmpfs", "tmpfs"),
        ("0:32", "/", "/boot/efi", "rw", "vfat", "/dev/sda2"),
        ("8:1", "/srv", "/mnt/bind", "rw", "ext4", "/dev/sda1"),
        ("8:3", "/", "/ro", "ro", "ext4", "/dev/sda3"),
        ("8:4", "/", "/a file", "rw", "ext4", "/dev/sda4"),
        ("0:33", "/", "/ceph", "rw", "ceph", "mon:/"),
    ];
    let mut host = host(&lines, []);
    host.fake.set(
        "/ceph",
        Sizes {
            files_available: u64::MAX,
            ..SIZES
        },
    );
    host.after(0);
    assert_eq!(
        host.live(),
        [
            "disk_inodes./",
            "disk_space./",
            "disk_space./boot/efi",
            "disk_space./ceph",
        ]
    );
    let space = host.recorder.chart("disk_space./").unwrap();
    assert_eq!(
        (&*space.plugin, &*space.module, &*space.family),
        ("diskspace.plugin", "", "/")
    );
    let values = ["avail", "used", "reserved_for_root"].map(|d| space.value(d).unwrap());
    assert_eq!(values, [30, 60, 10]);
    assert_eq!(space.dimensions[0].multiplier, 4096);
    assert_eq!(space.label("mount_point"), Some("/"));
    assert_eq!(space.label("mount_root"), Some("/"));
    let inodes = host.recorder.chart("disk_inodes./").unwrap();
    assert_eq!(inodes.value("used"), Some(30));

    let table = MountPointsTable::read(&host.main.both.setup);
    let points: Vec<&str> = table.rows.iter().map(|r| &*r.mount_point).collect();
    assert_eq!(points, ["/", "/boot/efi", "/ceph"]);
    assert!((table.rows[0].used_percent - 200.0 / 3.0).abs() < 1e-9);
    assert!(table.rows[1].inodes_used.is_nan());
    let json = String::from_utf8(table.to_json("host", 100)).unwrap();
    assert!(json.contains("\"iReserved\"") && json.contains("\"default_sort_column\":\"Used%\""));

    // the bind mount stands in when the other one is gone
    host.mounts(&lines[1..]);
    host.after(15);
    assert!(host.live().contains(&"disk_space./mnt/bind".into()));
    assert!(!host.live().contains(&"disk_space./".into()));
    assert_eq!(MountPointsTable::read(&host.main.both.setup).rows.len(), 3);
}

#[test]
fn options_of_mount_points() {
    let lines = [ROOT, ("8:2", "/", "/ro", "ro", "ext4", "/dev/sda2")];
    let options = [
        ("plugin:proc:diskspace:/", "inodes usage", "no"),
        ("plugin:proc:diskspace:/ro", "space usage", "yes"),
        (
            "plugin:proc:/proc/diskstats",
            "exclude space metrics on paths",
            "/r",
        ),
    ];
    let mut host = host(&lines, options);
    host.after(0);
    // the old place of the option makes its words prefixes, so `/ro` is excluded and the override wins
    assert_eq!(host.live(), ["disk_space./", "disk_space./ro"]);
}

#[test]
fn a_mount_point_that_hangs_moves_to_the_slow_thread() {
    let nfs = ("0:40", "/", "/hang", "rw", "nfs4", "server:/data");
    let mut host = host(&[ROOT, nfs], []);
    host.after(0);
    assert!(host.live().contains(&"disk_space./hang".into()));

    host.fake.hang("/hang", true);
    let started = Instant::now();
    host.after(1);
    host.after(1);
    host.after(1);
    // it is waited for once
    assert!(started.elapsed() < Duration::from_secs(1));
    let root = host.recorder.chart("disk_space./").unwrap();
    assert_eq!(root.updates, 4);
    // the slow thread does not wait for what still hangs
    let started = Instant::now();
    host.slow_pass();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(host.recorder.chart("disk_space./hang").unwrap().updates, 1);

    // the server is back
    host.fake.hang("/hang", false);
    std::thread::sleep(Duration::from_millis(50));
    host.slow_pass();
    let chart = host.recorder.chart("disk_space./hang").unwrap();
    assert!(!chart.obsolete);
    assert_eq!((chart.updates, chart.update_every), (1, SLOW_UPDATE_EVERY));
    assert_eq!(MountPointsTable::read(&host.main.both.setup).rows.len(), 2);
}

#[test]
fn a_mount_point_that_hangs_from_the_start_delays_nothing() {
    let nfs = ("0:40", "/", "/hang", "rw", "nfs4", "server:/data");
    let mut host = host(&[nfs, ROOT], []);
    host.fake.hang("/hang", true);
    host.after(0);
    assert_eq!(host.live(), ["disk_inodes./", "disk_space./"]);
    host.after(1);
    host.slow_pass();
    host.fake.hang("/hang", false);
}

#[test]
fn zfs_datasets_without_a_quota() {
    let lines = [
        ("0:50", "/", "/tank", "rw", "zfs", "tank"),
        ("0:51", "/", "/tank/all", "rw", "zfs", "tank/all"),
        ("0:52", "/", "/tank/quota", "rw", "zfs", "tank/quota"),
    ];
    let mut host = host(&lines, []);
    host.fake.set(
        "/tank/quota",
        Sizes {
            blocks: 50,
            ..SIZES
        },
    );
    host.after(0);
    let live = host.live();
    assert!(live.contains(&"disk_space./tank".into()));
    assert!(!live.contains(&"disk_space./tank/all".into()));
    assert!(live.contains(&"disk_space./tank/quota".into()));
}

#[test]
fn a_long_pass_stretches_the_interval() {
    assert_eq!(stretched(5, Duration::from_secs(5)), 5);
    assert_eq!(stretched(5, Duration::from_secs(8)), 15);
    assert_eq!(stretched(5, Duration::from_secs(20)), 30);
}
