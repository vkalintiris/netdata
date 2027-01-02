// SPDX-License-Identifier: GPL-3.0-or-later
//! Over a `mountinfo` made here, with filesystems that answer as told, or not at all.

use std::{
    collections::HashMap,
    fs, io,
    path::Path,
    sync::{Arc, Condvar, PoisonError},
};

use tempfile::TempDir;

use super::*;
use crate::{MemoryOptions, Recorder, Tick};

#[derive(Default)]
struct Held {
    /// Calls on these do not return.
    paths: HashSet<String>,
    /// But this many of them do.
    allowed: HashMap<String, usize>,
}

#[derive(Default)]
struct Fake {
    sizes: Mutex<HashMap<String, Sizes>>,
    held: Mutex<Held>,
    released: Condvar,
    calls: Mutex<HashMap<String, usize>>,
}

impl Fake {
    fn wait(&self, path: &Path) {
        let path = path.to_string_lossy().into_owned();
        *lock(&self.calls).entry(path.clone()).or_default() += 1;
        let blocked = |held: &mut Held| {
            held.paths.contains(&path) && held.allowed.get(&path).is_none_or(|n| *n == 0)
        };
        let held = self.released.wait_while(lock(&self.held), blocked);
        let mut held = held.unwrap_or_else(PoisonError::into_inner);
        if let Some(allowed) = held.allowed.get_mut(&path) {
            *allowed = allowed.saturating_sub(1);
        }
    }
    fn hang(&self, path: &str, hangs: bool) {
        let mut held = lock(&self.held);
        held.allowed.remove(path);
        if hangs {
            held.paths.insert(path.into());
        } else {
            held.paths.remove(path);
        }
        drop(held);
        self.released.notify_all();
    }
    /// One call on a path that hangs returns. Waits until that call took its leave, so that a later one cannot.
    fn answer_one(&self, path: &str) {
        *lock(&self.held).allowed.entry(path.into()).or_default() += 1;
        self.released.notify_all();
        let left = || lock(&self.held).allowed.get(path).copied();
        nd_test::wait_until("a call to answer", || left().is_none_or(|n| n == 0));
    }
    fn calls(&self, path: &str) -> usize {
        lock(&self.calls).get(path).copied().unwrap_or(0)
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

/// How long a test with a mount point that hangs waits for an answer. Long enough that a helper of a busy host is not taken
/// for one that hangs.
const CALM: Duration = Duration::from_millis(500);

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
    numbered(0, lines)
}

/// The mounts have the numbers from `first` on.
fn numbered(first: usize, lines: &[Line]) -> String {
    let line = |(at, (device, root, point, options, filesystem, source)): (usize, &Line)| {
        let at = first + at;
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
    let setup = Setup::bare(MemoryOptions::new(options), dir.path().into(), 1);
    let env = setup.env(&MODULE);
    // nothing hangs unless a test says so, and then it says how long it waits
    let (main, slow) = Diskspace::new(&env, fake.clone(), nd_test::LIMIT).unwrap();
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
    fn wait_for_answers(&mut self, patience: Duration) {
        self.main.patience = patience;
        self.slow.patience = patience;
    }
    fn mounts(&self, lines: &[Line]) {
        let path = self.dir.path().join("proc/self/mountinfo");
        fs::write(path, mountinfo_of(lines)).unwrap();
    }
    fn live(&self) -> Vec<String> {
        self.recorder.live()
    }
    /// Passes of the slow thread until `done`, as an answer takes a moment to arrive.
    fn pass_until(&mut self, done: impl Fn(&Self) -> bool) {
        nd_test::wait_until("the slow thread to get there", || {
            self.slow_pass();
            done(self)
        });
    }
    fn updates(&self, chart: &str) -> usize {
        self.recorder.chart(chart).map_or(0, |c| c.updates)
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

const NFS: Line = ("0:40", "/", "/hang", "rw", "nfs4", "server:/data");

#[test]
fn a_mount_point_that_hangs_costs_one_call_and_comes_back() {
    let mut host = host(&[ROOT, NFS], []);
    host.after(0);
    assert!(host.live().contains(&"disk_space./hang".into()));

    host.wait_for_answers(CALM);
    host.fake.hang("/hang", true);
    let asked = host.fake.calls("/hang");
    host.after(1);
    // from here on it is not waited for again
    host.wait_for_answers(nd_test::LIMIT * 2);
    let started = Instant::now();
    host.slow_pass();
    for _ in 0..2 {
        host.after(1);
        host.slow_pass();
    }
    assert!(started.elapsed() < nd_test::LIMIT);
    assert_eq!(host.fake.calls("/hang"), asked + 1);
    assert_eq!(host.updates("disk_space./"), 4);
    assert_eq!(host.updates("disk_space./hang"), 1);

    // the server is back
    host.fake.hang("/hang", false);
    // the chart is made again, with the interval of the slow thread
    host.pass_until(|host| {
        let chart = host.recorder.chart("disk_space./hang").unwrap();
        chart.update_every == SLOW_UPDATE_EVERY && chart.updates == 1
    });
    assert_eq!(MountPointsTable::read(&host.main.both.setup).rows.len(), 2);
}

#[test]
fn two_long_answers_in_a_row_are_slow() {
    let limit = Duration::from_millis(10);
    let slow_after = |answers: &[u64]| {
        let mut pace = Pace::default();
        for taken in answers {
            pace.answered(Duration::from_millis(*taken), limit);
        }
        pace.slow
    };
    assert!(!slow_after(&[30, 1, 30, 1]));
    assert!(slow_after(&[1, 30, 30]));
    assert!(slow_after(&[30, 30, 1]));
}

/// Every call takes longer than is waited for, as on a far server.
#[test]
fn a_mount_point_that_is_always_late_is_charted_all_the_same() {
    let mut host = host(&[NFS], []);
    host.wait_for_answers(CALM);
    host.fake.hang("/hang", true);
    host.after(0);
    assert_eq!((host.fake.calls("/hang"), host.live().len()), (1, 0));

    // that it is a directory, then its sizes
    host.fake.answer_one("/hang");
    host.after(1);
    host.pass_until(|host| host.fake.calls("/hang") == 2);
    for turn in 1..=3 {
        host.slow_pass();
        assert_eq!(host.updates("disk_space./hang"), turn - 1);
        host.fake.answer_one("/hang");
        host.pass_until(|host| host.updates("disk_space./hang") == turn);
        // the next call is under way, and only that one
        host.pass_until(|host| host.fake.calls("/hang") >= 2 + turn);
        assert_eq!(host.fake.calls("/hang"), 2 + turn);
    }
    host.fake.hang("/hang", false);
}

#[test]
fn the_slow_thread_waits_for_its_mount_points_together() {
    // so many that waiting for one after the other takes longer than the limit
    let many = nd_test::LIMIT.as_millis() / CALM.as_millis() * 2;
    let line = |number| -> Line {
        let device = format!("0:{}", 41 + number).leak();
        let point = format!("/mount{number}").leak();
        (device, "/", point, "rw", "nfs4", "server:/data")
    };
    let lines: Vec<Line> = (0..many).map(line).collect();
    let mut host = host(&lines, []);
    let hang = |host: &Host, hangs| lines.iter().for_each(|l| host.fake.hang(l.2, hangs));

    // they are late, so the slow thread gets them
    host.main.patience = Duration::from_millis(1);
    hang(&host, true);
    host.after(0);
    host.after(1);
    hang(&host, false);
    // the directory answers, then the sizes
    host.pass_until(|host| host.live().len() == 2 * lines.len());
    // a late answer has the next call sent at once: none of those may be left, so that the next pass asks
    host.pass_until(|host| {
        let slow = lock(&host.main.both.slow);
        slow.iter().all(|(_, entry)| lock(entry).pending.is_none())
    });

    host.slow.patience = CALM;
    hang(&host, true);
    let started = Instant::now();
    host.slow_pass();
    assert!(started.elapsed() < nd_test::LIMIT);
    hang(&host, false);
}

#[test]
fn an_answer_about_a_mount_that_is_gone_is_dropped() {
    let mut host = host(&[ROOT, NFS], []);
    host.after(0);
    host.wait_for_answers(CALM);
    host.fake.hang("/hang", true);
    host.after(1);
    let updates = host.updates("disk_space./hang");

    // another filesystem is mounted there while the call runs
    let path = host.dir.path().join("proc/self/mountinfo");
    let other = ("0:50", "/", "/hang", "rw", "nfs4", "other:/data");
    fs::write(path, numbered(7, &[ROOT, other])).unwrap();
    host.fake.answer_one("/hang");
    host.after(15);
    let asked = host.fake.calls("/hang");
    host.slow_pass();
    assert_eq!(host.updates("disk_space./hang"), updates);
    assert_eq!(host.fake.calls("/hang"), asked + 1);

    // and then it is unmounted while the next call runs
    host.mounts(&[ROOT]);
    host.after(15);
    host.fake.hang("/hang", false);
    host.slow_pass();
    assert!(!host.live().contains(&"disk_space./hang".into()));
    assert_eq!(MountPointsTable::read(&host.main.both.setup).rows.len(), 1);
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

/// Without the heuristic the user names what is left out; it has a say for datasets only.
#[test]
fn zfs_datasets_named_by_the_user() {
    let lines = [
        ("0:50", "/", "/tank", "rw", "zfs", "tank"),
        ("0:51", "/", "/tank/all", "rw", "zfs", "tank/all"),
        ("0:52", "/", "/tank/scratch", "rw", "zfs", "tank/scratch"),
    ];
    let section = "plugin:proc:diskspace";
    let options = [
        (section, "zfs datasets heuristic", "no"),
        (
            section,
            "exclude zfs datasets on paths",
            "/tank /tank/scratch",
        ),
    ];
    let mut host = host(&lines, options);
    host.after(0);
    let live = host.live();
    assert!(live.contains(&"disk_space./tank".into()));
    assert!(live.contains(&"disk_space./tank/all".into()));
    assert!(!live.contains(&"disk_space./tank/scratch".into()));
}

const POINTS: [&str; 5] = ["/a", "/b", "/c", "/d", "/e"];

/// A mount point at each of [`POINTS`], all of them charted once.
fn five() -> Host {
    let lines = [
        ("8:1", "/", "/a", "rw", "ext4", "/dev/sda1"),
        ("8:2", "/", "/b", "rw", "ext4", "/dev/sda2"),
        ("8:3", "/", "/c", "rw", "ext4", "/dev/sda3"),
        ("8:4", "/", "/d", "rw", "ext4", "/dev/sda4"),
        ("8:5", "/", "/e", "rw", "ext4", "/dev/sda5"),
    ];
    let mut host = host(&lines, []);
    host.wait_for_answers(CALM);
    host.after(0);
    host
}

fn space_updates(host: &Host, point: &str) -> usize {
    host.updates(&format!("disk_space.{point}"))
}

#[test]
fn mount_points_that_hang_stop_no_other_one_of_the_pass() {
    for hung in [&["/a"][..], &["/e"], &["/a", "/b", "/d"]] {
        let mut host = five();
        // one helper is enough for a pass
        host.after(1);
        assert_eq!(host.main.prober.started(), 1);
        hung.iter().for_each(|p| host.fake.hang(p, true));
        for turn in 3..=4 {
            host.after(1);
            for point in POINTS {
                let hangs = hung.contains(&point);
                // one that hangs was asked once more, and never again
                let (updates, calls) = if hangs { (2, 4) } else { (turn, turn + 1) };
                assert_eq!(space_updates(&host, point), updates, "{point} of {hung:?}");
                assert_eq!(host.fake.calls(point), calls, "{point} of {hung:?}");
            }
        }
        assert_eq!(host.main.prober.started(), hung.len() + 1);
        hung.iter().for_each(|p| host.fake.hang(p, false));
    }
}

#[test]
fn one_of_several_that_hang_comes_back_alone() {
    let mut host = five();
    let hung = ["/b", "/c", "/d"];
    hung.iter().for_each(|p| host.fake.hang(p, true));
    host.after(1);
    // the slow thread gets them from the next pass
    host.after(1);

    host.fake.hang("/c", false);
    host.pass_until(|host| {
        let chart = host.recorder.chart("disk_space./c").unwrap();
        chart.update_every == SLOW_UPDATE_EVERY && chart.updates == 1
    });
    for point in ["/b", "/d"] {
        assert_eq!(
            (space_updates(&host, point), host.fake.calls(point)),
            (1, 3)
        );
        host.fake.hang(point, false);
    }
}

#[test]
fn a_mount_point_that_hangs_does_not_keep_the_stop_waiting() {
    let mut host = five();
    // only the stop can end the wait
    host.main.patience = nd_test::LIMIT * 2;
    host.fake.hang("/b", true);
    let fake = host.fake.clone();
    let stop = host.main.env.stop().clone();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            nd_test::wait_until("the call that hangs", || fake.calls("/b") >= 3);
            stop.set();
        });
        let started = Instant::now();
        host.after(1);
        assert!(started.elapsed() < nd_test::LIMIT);
    });
    // what was answered before is charted, and nothing is asked any more
    assert_eq!(space_updates(&host, "/a"), 2);
    let calls = POINTS.map(|p| host.fake.calls(p));
    assert_eq!(calls, [3, 3, 2, 2, 2]);
    host.after(1);
    host.slow_pass();
    assert_eq!(POINTS.map(|p| host.fake.calls(p)), calls);
    host.fake.hang("/b", false);
}

#[test]
fn there_are_no_more_helpers_than_the_limit() {
    let fake = Arc::new(Fake::default());
    POINTS.iter().for_each(|p| fake.set(p, SIZES));
    let prober = Prober::new(fake.clone(), Arc::default(), 2);

    let pass = || {
        let paths = POINTS[..4].iter().map(std::path::PathBuf::from).collect();
        prober.call_all(paths, |fs, path| fs.sizes(path), CALM)
    };
    let kinds = |answers: &[Wait<Sizes>]| -> String {
        let kind = |answer: &Wait<Sizes>| match answer {
            Wait::Done(..) => 'd',
            Wait::Late(_) => 'l',
            Wait::Unasked => 'u',
        };
        answers.iter().map(kind).collect()
    };
    fake.hang("/a", true);
    fake.hang("/b", true);

    let first = pass();
    assert_eq!(kinds(&first), "lluu");
    // while all of them hang, nothing is asked
    assert_eq!(kinds(&pass()), "uuuu");
    assert_eq!((prober.started(), fake.calls("/c")), (2, 0));

    fake.hang("/a", false);
    fake.hang("/b", false);
    for answer in first {
        if let Wait::Late(call) = answer {
            let until = std::time::Instant::now() + nd_test::LIMIT;
            assert!(matches!(call.wait(until), Wait::Done(..)));
        }
    }
    // the helpers that came back are used again
    assert_eq!(kinds(&pass()), "dddd");
    assert_eq!(prober.started(), 2);
}
