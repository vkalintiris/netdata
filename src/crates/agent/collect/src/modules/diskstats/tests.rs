// SPDX-License-Identifier: GPL-3.0-or-later
//! Over a tree made here. The rules are those of C, compared over such a tree with `tools/compare_charts.py`; the
//! device nodes of the tree are files with their numbers, as a test has no block devices.

use std::{fs, os::unix::fs::symlink, path::Path};

use tempfile::TempDir;

use super::*;
use crate::{Rig, functions::BlockDevicesTable, proc_module};

fn numbers(path: &Path) -> Option<(u64, u64)> {
    let text = fs::read_to_string(path).ok()?;
    let (major, minor) = text.trim().split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

const FAKE: ModuleDef = proc_module(
    "/proc/diskstats",
    "diskstats",
    Start::Module(|env| start_with(env, numbers)),
);

fn write(host: &Path, path: &str, text: &str) {
    let path = host.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn link(host: &Path, at: &str, to: &str) {
    let at = host.join(at);
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    symlink(to, at).unwrap();
}

/// A line of 20 words. All counters are multiples of `n`.
fn line(device: (u32, u32), name: &str, n: u64) -> String {
    let (major, minor) = device;
    let counters = [
        10, 1, 800, 30, 20, 2, 1600, 100, 3, 500, 700, 4, 5, 4000, 40, 6, 90,
    ];
    let counters = counters.map(|c| (c * n).to_string()).join(" ");
    format!("{major:4} {minor:7} {name} {counters}\n")
}

const DISKS: [((u32, u32), &str); 5] = [
    ((8, 0), "sda"),
    ((8, 1), "sda1"),
    ((253, 0), "dm-0"),
    ((7, 0), "loop0"),
    ((252, 0), "bcache0"),
];

fn file(disks: &[((u32, u32), &str)], n: u64) -> String {
    disks.iter().map(|(d, name)| line(*d, name, n)).collect()
}

fn tree() -> TempDir {
    let dir = TempDir::new().unwrap();
    let host = dir.path();
    write(host, "proc/diskstats", &file(&DISKS, 1));
    write(
        host,
        "proc/self/mountinfo",
        "1 0 8:1 / /data rw - ext4 /dev/sda1 rw\n",
    );
    for (name, numbers) in [("sda", "8:0"), ("sda1", "8:1"), ("dm-0", "253:0")] {
        write(host, &format!("dev/{name}"), numbers);
    }
    write(host, "sys/block/sda/device/model", "Big Disk  \n");
    write(host, "sys/block/sda/device/serial", "S1\n");
    fs::create_dir_all(host.join("sys/block/dm-0")).unwrap();
    write(host, "sys/dev/block/8:1/partition", "1\n");
    write(
        host,
        "sys/devices/virtual/block/dm-0/dm/uuid",
        "LVM-abc123\n",
    );
    fs::create_dir_all(host.join("sys/devices/virtual/block/loop0")).unwrap();
    fs::create_dir_all(host.join("sys/block/bcache0/bcache")).unwrap();
    fs::create_dir_all(host.join("sys/devices/virtual/block/bcache0")).unwrap();
    link(host, "dev/mapper/vg-root", "../dm-0");
    link(host, "dev/disk/by-label/data", "../../sda1");
    link(host, "dev/disk/by-id/wwn-0x1", "../../sda");
    link(host, "dev/disk/by-id/ata-BIG_S1", "../../sda");
    for (file, text) in [
        ("dirty_data", "1.5M\n"),
        ("writeback_rate", "4.0k\n"),
        ("cache/congested", "0\n"),
        ("cache/cache_available_percent", "97\n"),
        ("stats_total/cache_hits", "1000\n"),
        ("stats_five_minute/cache_hit_ratio", "55\n"),
        (
            "cache/cache0/priority_stats",
            "Unused:\t\t40%\nClean: 30%\nDirty: 20%\nMetadata: 5%\nAverage: 1234\n",
        ),
    ] {
        write(host, &format!("sys/block/bcache0/bcache/{file}"), text);
    }
    dir
}

fn rig<'a>(host: &TempDir, options: impl IntoIterator<Item = (&'a str, &'a str)>) -> Rig {
    let options = options
        .into_iter()
        .map(|(name, value)| ("plugin:proc:/proc/diskstats", name, value));
    Rig::start(&FAKE, host.path(), options).unwrap()
}

#[test]
fn names_types_and_values() {
    let host = tree();
    let mut rig = rig(&host, []);
    rig.collect().unwrap();
    write(host.path(), "proc/diskstats", &file(&DISKS, 3));
    rig.after(1).unwrap();
    let chart = |id: &str| rig.recorder.chart(id).unwrap_or_else(|| panic!("{id}"));

    let io = chart("disk.sda");
    assert_eq!((&*io.plugin, &*io.module), ("proc", "/proc/diskstats"));
    assert_eq!(io.value("writes"), Some(1600 * 3 * 512));
    assert_eq!(io.label("id"), Some("ata-BIG_S1"));
    assert_eq!(io.label("model"), Some("Big Disk"));
    assert_eq!(io.label("serial"), Some("S1"));
    assert_eq!(io.label("device_type"), Some("physical"));
    assert_eq!(chart("disk_backlog.sda").plugin, "proc.plugin");
    assert_eq!(chart("disk_backlog.sda").family, "sda");

    // busy grew by 1000 ms: it is never more than 100%
    assert_eq!(chart("disk_util.sda").value("utilization"), Some(100));
    // (90 - 30) / (30 - 10) reads
    assert_eq!(chart("disk_await.sda").value("reads"), Some(3000));
    // 1600 sectors in 20 reads
    assert_eq!(chart("disk_avgsz.sda").value("reads"), Some(80 * 512));
    assert_eq!(chart("disk_svctm.sda").value("svctm"), Some(16_666));
    assert_eq!(chart("disk_ext_avgsz.sda").value("discards"), Some(1000));
    assert_eq!(chart("disk_ext_await.sda").value("discards"), Some(10_000));
    assert_eq!(chart("disk_ext_await.sda").value("flushes"), Some(15_000));

    // the label of the filesystem names the partition, which has no charts by default
    assert!(rig.recorder.chart("disk.sda1").is_none());
    // the id of an LVM volume has its uuid, its name is that of the mapper
    let lvm = chart("disk.dm-0-abc123");
    assert_eq!(lvm.name, "disk.vg-root");
    assert_eq!(lvm.label("device"), Some("vg-root"));
    assert_eq!(lvm.label("device_type"), Some("virtual"));
    assert!(rig.recorder.chart("disk.loop0").is_none());

    // only the physical disks
    let system = chart("system.io");
    assert_eq!(system.value("in"), Some(800 * 3 * 512));

    assert_eq!(
        chart("disk_bcache_size.bcache0").value("dirty"),
        Some(3 << 19)
    );
    assert_eq!(
        chart("disk_bcache_rates.bcache0").value("writeback"),
        Some(4096)
    );
    assert_eq!(chart("disk_bcache.bcache0").value("hits"), Some(1000));
    assert!(
        rig.recorder
            .chart("disk_bcache_cache_alloc.bcache0")
            .is_none()
    );

    let table = BlockDevicesTable::read(&rig.setup);
    let devices: Vec<&str> = table.rows.iter().map(|r| &*r.device).collect();
    assert_eq!(devices, ["sda", "dm-0", "bcache0"]);
    let sda = &table.rows[0];
    // the recorder stores what was collected, scaled, without rates
    assert_eq!(sda.written, 1600.0 * 3.0 * 0.5 / 1024.0);
    assert_eq!((sda.busy_percent, sda.read_average_time), (100.0, 3.0));
    let json = String::from_utf8(table.to_json("host", 100)).unwrap();
    for part in [
        "\"status\":200",
        "\"ReadAvgSz\"",
        "\"default_sort_column\":\"Total\"",
        "\"expires\":101",
    ] {
        assert!(json.contains(part), "{part} in {json}");
    }
}

#[test]
fn disks_vanish_and_return() {
    let host = tree();
    let mut rig = rig(&host, []);
    rig.collect().unwrap();
    let all = rig.recorder.live();
    write(host.path(), "proc/diskstats", &file(&DISKS[1..], 2));
    rig.after(1).unwrap();
    assert!(!rig.recorder.live().contains(&"disk.sda".into()));
    assert_eq!(BlockDevicesTable::read(&rig.setup).rows.len(), 2);
    write(host.path(), "proc/diskstats", &file(&DISKS, 3));
    rig.after(1).unwrap();
    // the averages wait for the second sample of the new disk
    let now = rig.recorder.live();
    assert!(now.contains(&"disk.sda".into()) && !now.contains(&"disk_await.sda".into()));
    rig.after(1).unwrap();
    assert!(all.iter().all(|id| rig.recorder.live().contains(id)));
}

#[test]
fn charts_of_removed_disks_can_stay() {
    let host = tree();
    let mut rig = rig(&host, [("remove charts of removed disks", "no")]);
    rig.collect().unwrap();
    write(host.path(), "proc/diskstats", &file(&DISKS[1..], 2));
    rig.after(1).unwrap();
    assert!(rig.recorder.live().contains(&"disk.sda".into()));
    assert_eq!(BlockDevicesTable::read(&rig.setup).rows.len(), 3);
}

#[test]
fn options_of_disks() {
    let host = tree();
    let section = |name: &str| format!("plugin:proc:/proc/diskstats:{name}");
    let (sda, partition, lvm, lo) = (
        section("sda"),
        section("data"),
        section("vg-root"),
        section("loop0"),
    );
    let options = [
        (&*sda, "operations", "no"),
        (&*sda, "extended operations", "no"),
        (&*partition, "bandwidth", "yes"),
        (&*lvm, "enable", "no"),
        (&*lo, "enable", "yes"),
    ];
    let mut rig = Rig::start(&FAKE, host.path(), options).unwrap();
    rig.collect().unwrap();
    rig.after(1).unwrap();
    let live = rig.recorder.live();
    let has = |id: &str| live.contains(&id.into());
    assert!(has("disk.sda") && !has("disk_ops.sda") && !has("disk_await.sda"));
    assert!(has("disk_iotime.sda") && !has("disk_ext.sda"));
    // one chart of a partition, asked for by itself
    assert!(has("disk.sda1") && !has("disk_ops.sda1"));
    assert!(!has("disk.dm-0-abc123"));
    // excluded disks can be charted, but the Function leaves them out
    assert!(has("disk.loop0"));
    let table = BlockDevicesTable::read(&rig.setup);
    assert!(
        table
            .rows
            .iter()
            .all(|r| r.device != "loop0" && r.device != "sda1")
    );
    // devices register nothing
    assert_eq!(rig.options.section(&sda).len(), 2);
    let module = rig.options.section("plugin:proc:/proc/diskstats");
    assert!(
        module
            .iter()
            .any(|(name, _)| name == "performance metrics for disks with major 8")
    );
}
