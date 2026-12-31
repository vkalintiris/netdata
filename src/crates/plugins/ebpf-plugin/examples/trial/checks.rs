// SPDX-License-Identifier: GPL-3.0-or-later
//! For each subject: the work whose number is known, and where its programs should have counted it.

use std::{collections::BTreeMap, fmt, fs, path::Path, thread::sleep, time::Duration};

use aya::maps::Map;
use ebpf_plugin::{Loaded, choose::Counts, core::Way, counters};

use crate::{Error, How, work};

pub const SYNC_CALLS: [&str; 6] = [
    "sync",
    "syncfs",
    "msync",
    "fsync",
    "fdatasync",
    "sync_file_range",
];

pub const SUBJECTS: [&str; 21] = [
    "mount",
    "sync",
    "syncfs",
    "msync",
    "fsync",
    "fdatasync",
    "sync_file_range",
    "shm",
    "vfs",
    "process",
    "swap",
    "oomkill",
    "mdflush",
    "disk",
    "ext4",
    "xfs",
    "btrfs",
    "nfs",
    "zfs",
    "softirq",
    "hardirq",
];

/// `slack`: what the rest of the system may add meanwhile.
pub struct Count {
    what: String,
    got: u64,
    want: u64,
    slack: u64,
    may_be_none: bool,
}

impl Count {
    fn exact(what: &str, got: u64, want: u64) -> Self {
        Self::about(what, got, want, 0)
    }

    fn about(what: &str, got: u64, want: u64, slack: u64) -> Self {
        Self {
            what: what.to_owned(),
            got,
            want,
            slack,
            may_be_none: false,
        }
    }

    /// For what the objects of Netdata miss on some kernels, with the C plugin as well. Shown with a `~`.
    fn or_none(self) -> Self {
        Self {
            may_be_none: true,
            ..self
        }
    }

    fn is_none(&self) -> bool {
        self.may_be_none && self.got == 0 && self.want != 0
    }

    pub fn is_right(&self) -> bool {
        self.is_none() || (self.got >= self.want && self.got <= self.want + self.slack)
    }
}

impl fmt::Display for Count {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "{}{}={}/{}",
            if self.is_none() {
                "~"
            } else if self.is_right() {
                ""
            } else {
                "!"
            },
            self.what,
            self.got,
            self.want
        )
    }
}

fn mountpoint(fs: &str) -> String {
    format!("/mnt/gate-{fs}")
}

const FILESYSTEMS: [&str; 5] = ["ext4", "xfs", "btrfs", "nfs", "zfs"];

pub fn is_present(subject: &str) -> bool {
    match subject {
        "mdflush" => Path::new("/dev/md127").exists(),
        _ if FILESYSTEMS.contains(&subject) => {
            Path::new(&mountpoint(subject)).join("lost").exists()
        }
        _ => true,
    }
}

pub fn check(subject: &str, how: How, loaded: &mut Loaded) -> Result<Vec<Count>, Error> {
    match subject {
        "mount" => mount(how, loaded),
        "shm" => shm(loaded),
        "vfs" => vfs(how, loaded),
        "process" => process(loaded),
        "swap" => swap(loaded),
        "oomkill" => oomkill(loaded),
        "mdflush" => mdflush(loaded),
        "disk" => disk(loaded),
        "softirq" => softirq(loaded),
        "hardirq" => hardirq(loaded),
        _ if SYNC_CALLS.contains(&subject) => sync(subject, how, loaded),
        _ => filesystem(subject, how, loaded),
    }
}

/// The same work without programs of our own, to be watched by another.
pub fn just_work(subject: &str) {
    match subject {
        "mount" => work::mounts(20, 5, 7),
        "shm" => work::shm(10, 12, 14),
        "vfs" => _ = work::vfs_child(10),
        "process" => work::processes(200, 100),
        "swap" => _ = work::in_memory_cgroup("touch", 160, 64, true),
        "oomkill" => (0..5).for_each(|_| _ = work::in_memory_cgroup("touch", 160, 64, false)),
        "mdflush" => work::raid_flushes(50),
        "disk" => work::direct_reads("/dev/vda", 4096, 300),
        "softirq" | "hardirq" => work::interrupts(),
        _ if SYNC_CALLS.contains(&subject) => {
            work::sync(subject, if subject == "sync" { 30 } else { 200 })
        }
        _ => work::files(&mountpoint(subject), 40, 60, 50, 30),
    }
}

fn map<'a>(loaded: &'a Loaded, name: &str) -> Result<&'a Map, Error> {
    loaded
        .ebpf
        .map(name)
        .ok_or_else(|| format!("no map {name}").into())
}

/// How much each entry of an array of numbers grows while `work` runs.
fn growth(loaded: &Loaded, name: &str, work: impl FnOnce()) -> Result<Vec<u64>, Error> {
    let before = counters::array::<1>(map(loaded, name)?)?;
    work();
    let after = counters::array::<1>(map(loaded, name)?)?;
    Ok(after.iter().zip(&before).map(|([a], [b])| a - b).collect())
}

fn mount(how: How, loaded: &Loaded) -> Result<Vec<Count>, Error> {
    let g = growth(loaded, "tbl_mount", || work::mounts(20, 5, 7))?;
    let mut counts = vec![
        Count::exact("mount", g[0], 25),
        Count::about("umount", g[1], 27, 5),
    ];
    if how != How::Legacy(Counts::Calls) {
        counts.extend([
            Count::exact("mount_err", g[2], 5),
            Count::about("umount_err", g[3], 7, 5),
        ]);
    }
    Ok(counts)
}

fn sync(call: &str, how: How, loaded: &Loaded) -> Result<Vec<Count>, Error> {
    let table = match (how, call) {
        (How::Core(_), _) => "tbl_sync".to_owned(),
        (_, "sync_file_range") => "tbl_syncfr".to_owned(),
        _ => format!("tbl_{call}"),
    };
    let count = if call == "sync" { 30 } else { 200 };
    let g = growth(loaded, &table, || work::sync(call, count))?;
    Ok(vec![Count::about("calls", g[0], count, 6)])
}

fn shm(loaded: &mut Loaded) -> Result<Vec<Count>, Error> {
    count_processes(loaded, "shm_ctrl")?;
    let g = growth(loaded, "tbl_shm", || work::shm(10, 12, 14))?;
    let mut counts = vec![
        Count::exact("get", g[0], 10),
        Count::exact("at", g[1], 12),
        Count::exact("dt", g[2], 14),
        Count::exact("ctl", g[3], 10),
    ];
    // ct u64, tgid, uid, gid, name[16], then the four counters
    let own = process_words::<14>(loaded, "tbl_pid_shm", std::process::id())?;
    counts.push(Count::exact("own_process", own[9..13].iter().sum(), 46));
    Ok(counts)
}

fn vfs(how: How, loaded: &mut Loaded) -> Result<Vec<Count>, Error> {
    count_processes(loaded, "vfs_ctrl")?;
    let mut pid = 0;
    let g = growth(loaded, "tbl_vfs_stats", || pid = work::vfs_child(10))?;
    let idle_pid = work::vfs_child(0);
    let own = process_words::<34>(loaded, "tbl_vfs_pid", pid)?;
    let idle = process_words::<34>(loaded, "tbl_vfs_pid", idle_pid)?;
    let names = [
        "write", "writev", "read", "readv", "unlink", "fsync", "open", "create",
    ];
    let keys = [0, 3, 6, 9, 12, 14, 16, 18];
    let mut counts = Vec::new();
    for (at, name) in names.into_iter().enumerate() {
        let want = 10 * (at as u64 + 1);
        // ct (8 bytes), tgid, uid, gid and a name of 16 come before the counters
        let count = Count::exact(name, own[9 + at].saturating_sub(idle[9 + at]), want);
        // compilers put `vfs_fsync` into its only caller of importance
        counts.push(if name == "fsync" {
            count.or_none()
        } else {
            count
        });
        counts.push(Count::about(
            &format!("all_{name}"),
            g[keys[at]],
            own[9 + at],
            3000,
        ));
    }
    if how != How::Legacy(Counts::Calls) && how != How::Core(Way::Probe) {
        // not bytes, but the sum of their logarithms: 6 for each write of 100
        counts.push(Count::about("write_log2_bytes", g[2], 60, 1000));
    }
    Ok(counts)
}

fn process(loaded: &mut Loaded) -> Result<Vec<Count>, Error> {
    count_processes(loaded, "process_ctrl")?;
    let g = growth(loaded, "tbl_total_stats", || work::processes(200, 100))?;
    // every new task counts as a fork, and every `exec` once more; only threads count as clones
    Ok(vec![
        Count::about("exit", g[0], 300, 300),
        Count::about("release", g[1], 300, 300),
        Count::about("fork", g[2], 500, 300),
        // the older objects do not find the flags of the call
        Count::about("clone", g[4], 100, 30).or_none(),
    ])
}

fn swap(loaded: &mut Loaded) -> Result<Vec<Count>, Error> {
    count_processes(loaded, "swap_ctrl")?;
    let before = vmstat();
    let g = growth(loaded, "tbl_swap", || {
        work::in_memory_cgroup("touch", 160, 64, true);
    })?;
    let after = vmstat();
    let (reads, writes) = (
        after["pswpin"] - before["pswpin"],
        after["pswpout"] - before["pswpout"],
    );
    if writes == 0 {
        return Err("nothing was swapped".into());
    }
    let slack = |n: u64| n / 100 + 5;
    Ok(vec![
        Count::about(
            "read",
            g[0],
            reads - slack(reads).min(reads),
            2 * slack(reads),
        ),
        Count::about(
            "write",
            g[1],
            writes - slack(writes).min(writes),
            2 * slack(writes),
        ),
    ])
}

fn oomkill(loaded: &Loaded) -> Result<Vec<Count>, Error> {
    let before = vmstat()["oom_kill"];
    let killed: Vec<u32> = (0..5)
        .map(|_| work::in_memory_cgroup("touch", 160, 64, false))
        .collect();
    let kills = vmstat()["oom_kill"] - before;
    let table: BTreeMap<u32, Vec<[u8; 1]>> = counters::hash(map(loaded, "tbl_oomkill")?)?;
    let found = killed.iter().filter(|pid| table.contains_key(pid)).count();
    Ok(vec![
        Count::exact("kills", kills, 5),
        Count::exact("entries", table.len() as u64, 5),
        Count::exact("right_pid", found as u64, 5),
    ])
}

fn mdflush(loaded: &Loaded) -> Result<Vec<Count>, Error> {
    let read = || -> Result<BTreeMap<u32, Vec<[u64; 1]>>, Error> {
        Ok(counters::hash(map(loaded, "tbl_mdflush")?)?)
    };
    let total = |t: &BTreeMap<u32, Vec<[u64; 1]>>| t.get(&127).map_or(0, |c| counters::sum(c)[0]);
    let before = total(&read()?);
    work::raid_flushes(50);
    Ok(vec![Count::exact("md127", total(&read()?) - before, 50)])
}

fn disk(loaded: &Loaded) -> Result<Vec<Count>, Error> {
    let read = || -> Result<BTreeMap<u32, u64>, Error> {
        let table: BTreeMap<[u32; 2], Vec<[u64; 1]>> =
            counters::hash(map(loaded, "tbl_disk_iocall")?)?;
        let mut disks = BTreeMap::new();
        for ([_bin, device], copies) in table {
            *disks.entry(device).or_default() += counters::sum(&copies)[0];
        }
        Ok(disks)
    };
    let mut counts = Vec::new();
    for (name, size) in [("vda", 4096), ("sr0", 2048)] {
        let Some(number) = device_number(name) else {
            continue;
        };
        sleep(Duration::from_millis(300));
        let before = (read()?, disk_requests(name));
        work::direct_reads(&format!("/dev/{name}"), size, 300);
        sleep(Duration::from_millis(300));
        let after = (read()?, disk_requests(name));
        if !after.0.contains_key(&number) {
            eprintln!("disks: {:?}, not {number}", after.0);
        }
        let got = after.0.get(&number).copied().unwrap_or(0)
            - before.0.get(&number).copied().unwrap_or(0);
        // flushes are requests too, but older kernels do not have them in their statistics
        counts.push(Count::about(name, got, after.1 - before.1, 20).or_none());
        counts.push(Count::about(
            &format!("{name}_reads"),
            after.1 - before.1,
            300,
            200,
        ));
    }
    Ok(counts)
}

fn device_number(name: &str) -> Option<u32> {
    let text = fs::read_to_string(format!("/sys/block/{name}/dev")).ok()?;
    let (major, minor) = text.trim().split_once(':')?;
    let (major, minor): (u32, u32) = (major.parse().ok()?, minor.parse().ok()?);
    // `new_encode_dev` of the kernel
    Some((minor & 0xff) | major << 8 | (minor & !0xff) << 12)
}

fn disk_requests(name: &str) -> u64 {
    let text = fs::read_to_string(format!("/sys/block/{name}/stat")).unwrap();
    let fields: Vec<u64> = text
        .split_whitespace()
        .map(|f| f.parse().unwrap())
        .collect();
    [0, 4, 11, 15].iter().filter_map(|at| fields.get(*at)).sum()
}

fn filesystem(fs: &str, how: How, loaded: &mut Loaded) -> Result<Vec<Count>, Error> {
    if let Some(addresses) = loaded.ebpf.map_mut("tbl_ext_addr") {
        let address = symbol("btrfs_file_operations").ok_or("no address")?;
        aya::maps::HashMap::<_, u32, u64>::try_from(addresses)?.insert(0, address, 0)?;
    }
    let table = if matches!(how, How::Core(_)) {
        "tbl_fs".to_owned()
    } else {
        format!("tbl_{fs}")
    };
    let g = growth(loaded, &table, || {
        work::files(&mountpoint(fs), 40, 60, 50, 30)
    })?;
    let sums: Vec<u64> = g.chunks(24).map(|c| c.iter().sum()).collect();
    // the system uses its own root file system too; NFS 4 creates a file without opening it
    let busy = fs::read_to_string("/proc/mounts")?
        .lines()
        .any(|l| l.contains(&format!(" / {fs} ")));
    let slack = if busy { 200 } else { 0 };
    let (less, last) = if fs == "nfs" {
        (1, Count::about("getattr", sums[3], 30, 500))
    } else {
        (0, Count::about("sync", sums[3], 30, slack))
    };
    Ok(vec![
        Count::about("read", sums[0], 60, slack),
        Count::about("write", sums[1], 50, slack),
        Count::about("open", sums[2], 40 - less, slack + less),
        last,
    ])
}

/// The kernel counts how often each kind ran, the programs measure how long: both must agree on which kinds ran at all.
fn softirq(loaded: &Loaded) -> Result<Vec<Count>, Error> {
    let kinds = || rows("/proc/softirqs");
    let (before, start) = (counters::array::<2>(map(loaded, "tbl_softirq")?)?, kinds());
    work::interrupts();
    let (after, end) = (counters::array::<2>(map(loaded, "tbl_softirq")?)?, kinds());
    let names = [
        "HI", "TIMER", "NET_TX", "NET_RX", "BLOCK", "IRQ_POLL", "TASKLET", "SCHED", "HRTIMER",
        "RCU",
    ];
    Ok(names
        .iter()
        .zip(after.iter().zip(&before))
        // old kernels name some kinds differently
        .filter_map(|(name, (a, b))| {
            Some(time_for(
                name,
                a[0] - b[0],
                end.get(*name)? - start.get(*name)?,
            ))
        })
        .collect())
}

fn hardirq(loaded: &Loaded) -> Result<Vec<Count>, Error> {
    let kinds = || rows("/proc/interrupts");
    // The first word is the time, the next when it began. CO-RE files have a third.
    let numbered = || -> Result<BTreeMap<u32, u64>, Error> {
        let table = map(loaded, "tbl_hardirq")?;
        Ok(match value_size(table) {
            16 => counters::hash::<u32, [u64; 2]>(table)?
                .iter()
                .map(|(k, c)| (*k, counters::sum(c)[0]))
                .collect(),
            24 => counters::hash::<u32, [u64; 3]>(table)?
                .iter()
                .map(|(k, c)| (*k, counters::sum(c)[0]))
                .collect(),
            size => return Err(format!("tbl_hardirq has values of {size}").into()),
        })
    };
    let fixed = || -> Result<Vec<u64>, Error> {
        let table = map(loaded, "tbl_hardirq_static")?;
        Ok(match value_size(table) {
            16 => counters::array::<2>(table)?.iter().map(|v| v[0]).collect(),
            24 => counters::array::<3>(table)?.iter().map(|v| v[0]).collect(),
            size => return Err(format!("tbl_hardirq_static has values of {size}").into()),
        })
    };
    let (before, before_numbered, start) = (fixed()?, numbered()?, kinds());
    work::interrupts();
    let (after, after_numbered, end) = (fixed()?, numbered()?, kinds());
    let grown =
        |name: &str| end.get(name).copied().unwrap_or(0) - start.get(name).copied().unwrap_or(0);
    let time = |at: usize| after[at] - before[at];
    let mut counts = vec![
        time_for("local_timer", time(8), grown("LOC")),
        time_for("reschedule", time(7), grown("RES")),
        time_for("function_calls", time(5) + time(6), grown("CAL")),
        time_for("irq_work", time(9), grown("IWI")),
    ];
    for (name, count) in &end {
        if let Ok(number) = name.parse::<u32>()
            && *count > start.get(name).copied().unwrap_or(0)
        {
            let time = after_numbered.get(&number).copied().unwrap_or(0)
                - before_numbered.get(&number).copied().unwrap_or(0);
            counts.push(time_for(&format!("irq{number}"), time, grown(name)));
        }
    }
    Ok(counts)
}

/// Something if it ran often, and less than 5 ms for each time. The programs add up whole microseconds and drop the rest.
fn time_for(name: &str, microseconds: u64, times: u64) -> Count {
    Count::about(
        &format!("{name}[us for {times}]"),
        microseconds,
        u64::from(times > 200),
        times * 5000,
    )
}

fn rows(file: &str) -> BTreeMap<String, u64> {
    let text = fs::read_to_string(file).unwrap();
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let (name, rest) = line.trim().split_once(':')?;
            Some((
                name.to_owned(),
                rest.split_whitespace()
                    .map_while(|n| n.parse::<u64>().ok())
                    .sum(),
            ))
        })
        .collect()
}

fn vmstat() -> BTreeMap<String, u64> {
    let text = fs::read_to_string("/proc/vmstat").unwrap();
    text.lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(k, v)| (k.to_owned(), v.parse().unwrap()))
        .collect()
}

fn symbol(name: &str) -> Option<u64> {
    let text = fs::read_to_string("/proc/kallsyms").ok()?;
    let line = text
        .lines()
        .find(|l| l.split_whitespace().nth(2) == Some(name))?;
    u64::from_str_radix(line.split_whitespace().next()?, 16).ok()
}

fn value_size(map: &Map) -> u32 {
    match map {
        Map::Array(m)
        | Map::PerCpuArray(m)
        | Map::HashMap(m)
        | Map::PerCpuHashMap(m)
        | Map::LruHashMap(m) => m.info().unwrap().value_size(),
        _ => 0,
    }
}

fn count_processes(loaded: &mut Loaded, control: &str) -> Result<(), Error> {
    let map = loaded.ebpf.map_mut(control).ok_or("no control map")?;
    Ok(counters::count_processes(
        map,
        true,
        counters::ProcessLevel::All,
    )?)
}

/// The entry of a process as 32-bit words, added up over the processors; 0 if there is none.
fn process_words<const N: usize>(loaded: &Loaded, name: &str, pid: u32) -> Result<[u64; N], Error> {
    let table = map(loaded, name)?;
    let mut total = [0; N];
    if value_size(table) as usize != N * 4 {
        return Err(format!("{name} has values of {}, not {}", value_size(table), N * 4).into());
    }
    let table: BTreeMap<u32, Vec<[u32; N]>> = counters::hash(table)?;
    for copy in table.get(&pid).into_iter().flatten() {
        for (total, word) in total.iter_mut().zip(copy) {
            *total += u64::from(*word);
        }
    }
    Ok(total)
}
