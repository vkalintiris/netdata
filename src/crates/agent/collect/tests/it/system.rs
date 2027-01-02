// SPDX-License-Identifier: GPL-3.0-or-later
//! The modules of the system and its memory over files made here. The expected values are those that the C daemon
//! collects from the same files.

use nd_collect::{Failure, Rig};
use tempfile::TempDir;

use crate::host::{host, module, write};

fn start(name: &str, host: &TempDir, options: &[(&str, &str, &str)]) -> Rig {
    let mut rig = Rig::start(module(name), host.path(), options.iter().copied()).unwrap();
    rig.collect().unwrap();
    rig
}

/// The ids of the dimensions and their values.
#[track_caller]
fn values(rig: &Rig, chart: &str) -> Vec<(String, i64)> {
    let chart = rig.recorder.chart(chart).expect(chart);
    let value = |d: &nd_collect::RecordedDimension| (d.id.clone(), d.value.unwrap());
    chart.dimensions.iter().map(value).collect()
}

fn owned(expected: &[(&str, i64)]) -> Vec<(String, i64)> {
    expected.iter().map(|(id, v)| ((*id).into(), *v)).collect()
}

#[test]
fn stat_takes_guest_time_out_of_user_time() {
    let host = host(&[(
        "proc/stat",
        "cpu  4006 86 1206 360006 206 30 34 38 42 14\ncpu0 1000 20 300 90000 50 6 7 8 9 2\n\
         intr 123456 0 1\nctxt 7654321\nprocesses 4242\nprocs_running 3\nprocs_blocked 1\n",
    )]);
    let rig = start(
        "/proc/stat",
        &host,
        &[("plugin:proc:/proc/stat", "per cpu core utilization", "yes")],
    );
    let expected = [
        ("guest_nice", 14),
        ("guest", 42),
        ("steal", 38),
        ("softirq", 34),
        ("irq", 30),
        ("user", 3964),
        ("system", 1206),
        ("nice", 72),
        ("iowait", 206),
        ("idle", 360_006),
    ];
    assert_eq!(values(&rig, "system.cpu"), owned(&expected));
    let core = rig.recorder.chart("cpu.cpu0").unwrap();
    assert_eq!((core.value("user"), core.priority), (Some(991), 1001));
    assert_eq!(rig.recorder.host_variable("active_processors"), Some(1.0));
}

#[test]
fn pressure_is_cut_to_hundredths() {
    let line = "avg10=1.23 avg60=4.56 avg300=7.89 total=1234567\n";
    let host = host(&[("proc/pressure/cpu", &format!("some {line}full {line}"))]);
    let rig = start("/proc/pressure", &host, &[]);
    assert_eq!(
        values(&rig, "system.cpu_some_pressure"),
        owned(&[("some 10", 123), ("some 60", 455), ("some 300", 789)])
    );
    assert!(rig.recorder.chart("system.cpu_full_pressure").is_none());
}

#[test]
fn interrupts_without_a_count_are_not_shown() {
    let host = host(&[(
        "proc/interrupts",
        "           CPU0       CPU1\n  0:          5          6   IO-APIC   2-edge      timer\n  \
         1:          0          0   IO-APIC   1-edge      i8042\nERR:          7\n",
    )]);
    let rig = start("/proc/interrupts", &host, &[]);
    assert_eq!(
        values(&rig, "system.interrupts"),
        owned(&[("0", 11), ("ERR", 7)])
    );
}

#[test]
fn shared_memory_and_queues_of_ipc() {
    let queue = |id: u32| format!("0 {id} 666 {} {} 0 0 0 0 0 0 0 0 0\n", 100 + id, 5 + id);
    let segment = |size: u32| format!("0 1 1600 {size} 1 1 2 0 0 0 0 0 0 0 0 0\n");
    let host = host(&[
        (
            "proc/sysvipc/msg",
            &format!("key msqid perms\n{}{}", queue(0), queue(3)),
        ),
        (
            "proc/sysvipc/shm",
            &format!("key shmid\n{}{}", segment(4096), segment(8192)),
        ),
    ]);
    let rig = start(
        "ipc",
        &host,
        &[("plugin:proc:ipc", "semaphore totals", "no")],
    );
    // the newest queue is the first dimension
    assert_eq!(
        values(&rig, "system.message_queue_messages"),
        owned(&[("3", 8), ("0", 5)])
    );
    assert_eq!(
        values(&rig, "system.shared_memory_segments"),
        owned(&[("segments", 2)])
    );
    assert_eq!(
        values(&rig, "system.shared_memory_bytes"),
        owned(&[("bytes", 12288)])
    );
}

#[test]
fn zram_disks() {
    let host = host(&[
        ("proc/devices", "Block devices:\n253 zram\n"),
        (
            "sys/block/zram0/mm_stat",
            "524288000 104857600 115343360 0 120000000 2000 100\n",
        ),
        ("sys/block/zram1/mm_stat", "0 0 0 0 0 0 0\n"),
        ("sys/block/sda/size", "1\n"),
    ]);
    let rig = start("/sys/block/zram", &host, &[]);
    assert_eq!(
        values(&rig, "mem.zram_usage.zram0"),
        owned(&[("compressed", 104_857_600), ("metadata", 10_485_760)])
    );
    assert_eq!(
        values(&rig, "mem.zram_ratio.zram0"),
        owned(&[("ratio", 500)])
    );
    assert_eq!(
        values(&rig, "mem.zram_efficiency.zram0"),
        owned(&[("percent", 909_090)])
    );
    // an empty disk: compressed all it has, and uses all it compressed
    assert_eq!(
        values(&rig, "mem.zram_ratio.zram1"),
        owned(&[("ratio", 100)])
    );
    assert_eq!(
        values(&rig, "mem.zram_efficiency.zram1"),
        owned(&[("percent", 1_000_000)])
    );
}

#[test]
fn pagetypes_that_are_empty_or_hidden_have_no_chart() {
    let orders: String = (0..11).map(|o| format!("{o:>7}")).collect();
    let row = |kind: &str, free: u32| {
        let free: String = (0..11).map(|_| format!("{free:>6} ")).collect();
        format!("Node    0, zone   Normal, type {kind:>12} {free}\n")
    };
    let text = format!(
        "Page block order: 9\nPages per block: 512\n\nFree pages count per migrate type at order{orders} \n{}{}{}",
        row("Unmovable", 0),
        row("Movable", 1),
        row("CMA", 1),
    );
    let host = host(&[("proc/pagetypeinfo", &text)]);
    let hidden = (
        "plugin:proc:/proc/pagetypeinfo",
        "hide charts id matching",
        "*CMA",
    );
    let rig = start("/proc/pagetypeinfo", &host, &[hidden]);
    let global = values(&rig, "mem.pagetype_global");
    assert_eq!(global[..3], owned(&[("0", 2), ("1", 4), ("2", 8)]));
    // the test sink makes the comma of the zone a dot; C keeps it in the id
    assert_eq!(
        rig.recorder.live(),
        ["mem.pagetype_Node0_Normal,_Movable", "mem.pagetype_global"]
    );
}

/// The kernel stops at 100000 blocks and writes `>100000`. C reads zero there.
#[test]
fn a_long_list_of_free_pages_is_not_empty() {
    let orders: String = (0..11).map(|o| format!("{o:>6} ")).collect();
    let text = format!(
        "Page block order: 9\nPages per block:  512\n\n\
         Free pages count per migrate type at order       {orders}\n\
         Node    0, zone   Normal, type      Movable >100000      2{}\n",
        "      0".repeat(9)
    );
    let host = host(&[("proc/pagetypeinfo", &text)]);
    let rig = start("/proc/pagetypeinfo", &host, &[]);
    let global = values(&rig, "mem.pagetype_global");
    assert_eq!(global[..3], owned(&[("0", 100_000), ("1", 4), ("2", 0)]));
}

#[test]
fn the_cache_of_zfs_that_shrinks_is_not_used_memory() {
    let host = host(&[(
        "proc/meminfo",
        "MemTotal: 1000 kB\nMemFree: 200 kB\nMemAvailable: 300 kB\nCached: 100 kB\nBuffers: 50 kB\n",
    )]);
    let mut rig = start("/proc/meminfo", &host, &[]);
    assert_eq!(
        rig.recorder.chart("system.ram").unwrap().value("used"),
        Some(650 * 1024)
    );
    rig.setup.shared.zfs_shrinkable.set(400 * 1024);
    rig.after(1).unwrap();
    let ram = rig.recorder.chart("system.ram").unwrap();
    assert_eq!(ram.value("used"), Some(250 * 1024));
    assert_eq!(ram.value("cached"), Some(500 * 1024));
}

#[test]
fn vmstat_has_only_what_the_kernel_counts() {
    // lines of /proc/vmstat of Linux 3.10
    let vmstat = "pgfault 6\npgmajfault 1\nthp_fault_alloc 45\nthp_fault_fallback 0\nthp_split 1\n\
                  thp_zero_page_alloc 0\n";
    let host = host(&[("proc/vmstat", vmstat), ("sys/kernel/mm/ksm/run", "1\n")]);
    let section = "plugin:proc:/proc/vmstat";
    let options = [
        (section, "transparent huge pages", "yes"),
        (section, "kernel same memory", "yes"),
    ];
    let rig = start("/proc/vmstat", &host, &options);
    assert_eq!(values(&rig, "mem.thp_split"), owned(&[("split", 1)]));
    assert_eq!(
        values(&rig, "mem.thp_faults"),
        owned(&[("alloc", 45), ("fallback", 0)])
    );
    for chart in ["mem.thp_file", "mem.thp_swapout", "mem.ksm_cow"] {
        assert!(rig.recorder.chart(chart).is_none(), "{chart}");
    }
}

#[test]
fn meminfo_has_only_what_the_kernel_counts() {
    // lines of /proc/meminfo of Linux 3.10
    let meminfo = "MemTotal: 1882236 kB\nMemFree: 200000 kB\nSlab: 100000 kB\nSReclaimable: 60000 kB\n\
                   SUnreclaim: 40000 kB\nAnonHugePages: 38912 kB\n";
    let host = host(&[("proc/meminfo", meminfo)]);
    let options = [("plugin:proc:/proc/meminfo", "transparent hugepages", "yes")];
    let rig = start("/proc/meminfo", &host, &options);
    let ids = |chart: &str| -> Vec<String> {
        values(&rig, chart).into_iter().map(|(id, _)| id).collect()
    };
    assert_eq!(ids("mem.thp"), ["anonymous"]);
    assert!(rig.recorder.chart("mem.thp_details").is_none());
    let kernel = ids("mem.kernel");
    assert!(
        kernel
            .iter()
            .all(|id| id != "Percpu" && id != "KReclaimable")
    );
}

#[test]
fn used_file_handles_and_their_share_of_the_limit() {
    let host = host(&[("proc/sys/fs/file-nr", "3072\t72\t400000\n")]);
    let mut rig = Rig::start(module("/proc/sys/fs/file-nr"), host.path(), []).unwrap();
    rig.collect().unwrap();
    let used = rig.recorder.chart("system.file_nr_used").unwrap();
    assert_eq!(used.value("used"), Some(3000));
    let utilization = rig.recorder.chart("system.file_nr_utilization").unwrap();
    assert_eq!(utilization.value("utilization"), Some(7500));

    write(host.path(), "proc/sys/fs/file-nr", "");
    assert!(matches!(rig.after(1), Err(Failure::Skip(_))));
}

#[test]
fn loadavg_has_a_slower_chart() {
    let host = host(&[
        ("proc/loadavg", "0.50 1.25 2.00 3/456 7890\n"),
        ("proc/sys/kernel/pid_max", "4194304\n"),
    ]);
    let mut rig = Rig::start(module("/proc/loadavg"), host.path(), []).unwrap();
    rig.collect().unwrap();
    for _ in 0..9 {
        rig.after(1).unwrap();
    }
    let load = rig.recorder.chart("system.load").unwrap();
    assert_eq!((load.updates, load.update_every), (2, 5));
    assert_eq!(load.value("load5"), Some(1250));
    let active = rig.recorder.chart("system.active_processes").unwrap();
    assert_eq!((active.updates, active.update_every), (10, 1));
    assert_eq!(active.value("active"), Some(456));
    assert_eq!(active.variables["pidmax"], 4_194_304.0);

    let path = host.path().join("proc/loadavg");
    assert_eq!(
        rig.options.section("plugin:proc:/proc/loadavg"),
        [
            ("filename to monitor", path.to_str().unwrap()),
            ("enable load average", "yes"),
            ("enable total processes", "yes"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
    );
    write(host.path(), "proc/loadavg", "0.50\n");
    assert!(matches!(rig.after(1), Err(Failure::Disable(_))));
}

#[test]
fn a_file_that_is_missing_stops_the_module_at_the_start() {
    let host = host(&[]);
    // some modules need no file, and modules with a loop of their own do not run in a rig
    for name in [
        "/proc/net/dev",
        "/proc/loadavg",
        "/proc/sys/fs/file-nr",
        "/proc/net/wireless",
    ] {
        assert!(Rig::start(module(name), host.path(), []).is_err());
    }
}
