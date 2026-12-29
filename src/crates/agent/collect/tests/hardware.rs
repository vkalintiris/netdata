// SPDX-License-Identifier: GPL-3.0-or-later
//! Filesystems, NFS and hardware over trees made here. The expected charts are those that the C daemon shows for such
//! trees (`tools/compare_charts.py` with their path options).

use std::{fs, os::unix::fs::symlink, path::Path};

use nd_collect::{Failure, ModuleDef, Recorded, Rig, modules};
use tempfile::TempDir;

fn module(name: &str) -> &'static ModuleDef {
    modules::ALL.iter().find(|m| m.name == name).unwrap()
}

fn write(host: &Path, path: &str, text: &str) {
    let path = host.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn write_all(host: &Path, dir: &str, files: &[(&str, &str)]) {
    for (file, text) in files {
        write(host, &format!("{dir}/{file}"), text);
    }
}

fn link(host: &Path, target: &str, path: &str) {
    let path = host.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    symlink(target, path).unwrap();
}

fn start(name: &str, host: &TempDir) -> Rig {
    Rig::start(module(name), host.path(), []).unwrap()
}

fn chart(rig: &Rig, id: &str) -> Recorded {
    rig.recorder.chart(id).unwrap()
}

/// Whether the chart is there and collected.
fn live(rig: &Rig, id: &str) -> bool {
    rig.recorder.chart(id).is_some_and(|chart| !chart.obsolete)
}

fn ids(rig: &Rig, id: &str) -> Vec<String> {
    let chart = chart(rig, id);
    chart.dimensions.iter().map(|d| d.id.clone()).collect()
}

const ARCSTATS: &str = "proc/spl/kstat/zfs/arcstats";

fn arcstats(more: &str) -> String {
    format!(
        "9 1 0x01 98 26656 5 6\nname type data\nhits 4 100\nmisses 4 20\nsize 4 5000\nc 4 6000\nc_min 4 1000\n\
         c_max 4 9000\np 4 2000\n{more}"
    )
}

#[test]
fn zfs_waits_for_a_pool_and_tells_what_it_gives_back() {
    let host = TempDir::new().unwrap();
    write(host.path(), ARCSTATS, &arcstats(""));
    let mut rig = start("/proc/spl/kstat/zfs/arcstats", &host);
    rig.collect().unwrap();
    assert!(rig.recorder.live().is_empty());
    assert_eq!(rig.setup.shared.zfs_shrinkable.get(), 0);

    fs::create_dir(host.path().join("proc/spl/kstat/zfs/tank")).unwrap();
    rig.after(1).unwrap();
    // all charts, also of counters that are zero, without those of a second level cache
    assert_eq!(rig.recorder.live().len(), 22);
    assert_eq!(rig.setup.shared.zfs_shrinkable.get(), 4000);
    assert_eq!(chart(&rig, "zfs.arc_size").value("target"), Some(6000));
    assert_eq!(ids(&rig, "zfs.reads").len(), 4);
    let breakdown = chart(&rig, "zfs.arc_size_breakdown");
    assert_eq!(
        (breakdown.value("recent"), breakdown.value("frequent")),
        (Some(2000), Some(4000))
    );

    // a second level cache appears, with keys that only newer versions have
    let more = "l2_hits 4 7\nl2_misses 4 3\nl2_size 4 10\na_new_key 4 1\n";
    write(host.path(), ARCSTATS, &arcstats(more));
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 26);
    assert_eq!(chart(&rig, "zfs.reads").value("l2reads"), Some(10));

    write(host.path(), ARCSTATS, "");
    assert!(matches!(rig.after(1), Err(Failure::Skip(_))));
}

const NFS: &str = "proc/net/rpc/nfs";

#[test]
fn nfs_shows_what_is_not_zero() {
    let host = TempDir::new().unwrap();
    write(host.path(), NFS, "net 0 0 0 0\nrpc 5 0 0\nproc3 22 0 0\n");
    let mut rig = start("/proc/net/rpc/nfs", &host);
    rig.collect().unwrap();
    assert_eq!(rig.recorder.live(), ["nfs.rpc"]);

    // a kernel with fewer procedures, and one with more than are known
    let more: Vec<_> = (1..=30).map(|n| n.to_string()).collect();
    let text = format!(
        "net 3 1 2 0\nrpc 0 0 0\nproc3 3 1 2 3\nproc2 30 {}\n",
        more.join(" ")
    );
    write(host.path(), NFS, &text);
    rig.after(1).unwrap();
    assert_eq!(
        rig.recorder.live(),
        ["nfs.net", "nfs.proc2", "nfs.proc3", "nfs.rpc"]
    );
    assert_eq!(chart(&rig, "nfs.net").value("tcp"), Some(2));
    // nothing to say: it is left as it was
    assert_eq!(chart(&rig, "nfs.rpc").updates, 1);
    assert_eq!(ids(&rig, "nfs.proc3"), ["null", "getattr", "setattr"]);
    assert_eq!(ids(&rig, "nfs.proc2").len(), 18);

    write(host.path(), NFS, "");
    rig.after(1).unwrap();
    assert_eq!(chart(&rig, "nfs.net").updates, 1);
}

#[test]
fn nfsd_reads_each_section_of_its_own() {
    let host = TempDir::new().unwrap();
    let text = "rc 0 0 0\nfh 0 0 0 0 0\nio 1000 0\nth 0 0 0.000 0.000 0.000 0.000 0.000 0.000 0.000 0.000 0.000 0.000\n\
                rpc 9 1 2\nproc4 2 4 5\nproc4ops 76 1 2 3\n";
    write(host.path(), "proc/net/rpc/nfsd", text);
    let mut rig = start("/proc/net/rpc/nfsd", &host);
    rig.collect().unwrap();
    // the line of rpc is too short, and no threads is a number too
    assert_eq!(
        rig.recorder.live(),
        ["nfsd.io", "nfsd.proc4", "nfsd.proc4ops", "nfsd.threads"]
    );
    assert_eq!(chart(&rig, "nfsd.proc4").value("read"), Some(5));
    assert_eq!(chart(&rig, "nfsd.proc4ops").value("future_op2"), Some(3));
}

const POOL: &str = "sys/fs/btrfs/1111";

fn pool(host: &Path) {
    write_all(host, POOL, &[("label", "data\n")]);
    for (kind, size) in [("data", 4), ("metadata", 2), ("system", 1)] {
        let bytes = |n: u64| format!("{}\n", n * size * 1_048_576);
        write_all(
            host,
            &format!("{POOL}/allocation/{kind}"),
            &[
                ("total_bytes", &bytes(100)),
                ("bytes_used", &bytes(30)),
                ("disk_total", &bytes(100)),
                ("disk_used", &bytes(35)),
            ],
        );
    }
    write(
        host,
        &format!("{POOL}/allocation/global_rsv_size"),
        "1048576\n",
    );
    write(host, "sys/block/sda/size", "4096000\n");
    link(
        host,
        "../../../../block/sda",
        &format!("{POOL}/devices/sda"),
    );
    write(
        host,
        &format!("{POOL}/devinfo/1/error_stats"),
        "write_errs 1\nread_errs 2\n",
    );
}

fn commits(host: &Path, commits: u64, total_ms: u64) {
    let text = format!(
        "commits {commits}\nlast_commit_ms 3\nmax_commit_ms 9\ntotal_commit_ms {total_ms}\nnew_key 1\n"
    );
    write(host, &format!("{POOL}/commit_stats"), &text);
}

#[test]
fn btrfs_pools_and_devices_come_and_go() {
    let host = TempDir::new().unwrap();
    let mut rig = start("/sys/fs/btrfs", &host);
    rig.collect().unwrap();
    assert!(rig.recorder.live().is_empty());

    pool(host.path());
    commits(host.path(), 10, 500);
    rig.after(60).unwrap();
    assert_eq!(rig.recorder.live().len(), 8);
    let disks = chart(&rig, "btrfs.disk_1111");
    assert_eq!(disks.name, "btrfs.disk_data");
    assert_eq!(disks.label("filesystem_uuid"), Some("1111"));
    // 4096000 sectors, less what is allocated
    assert_eq!(
        disks.value("unallocated"),
        Some(4_096_000 * 512 - 700 * 1_048_576)
    );
    let errors = chart(&rig, "btrfs.device_errors_dev1_1111");
    assert_eq!(
        (errors.value("read_errs"), errors.label("device_id")),
        (Some(2), Some("1"))
    );
    assert_eq!(chart(&rig, "btrfs.commits_1111").value("commits"), Some(0));

    commits(host.path(), 12, 600);
    rig.after(1).unwrap();
    assert_eq!(chart(&rig, "btrfs.commits_1111").value("commits"), Some(2));
    assert_eq!(
        chart(&rig, "btrfs.commits_perc_time_1111").value("commits"),
        Some(1000)
    );

    // a device that cannot be read is dropped at once, not shown without errors
    fs::remove_dir_all(host.path().join(POOL).join("devinfo/1")).unwrap();
    rig.after(1).unwrap();
    rig.after(1).unwrap();
    assert!(!live(&rig, "btrfs.device_errors_dev1_1111"));
    assert_eq!(rig.recorder.live().len(), 7);

    fs::remove_file(host.path().join(POOL).join("commit_stats")).unwrap();
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 4);

    fs::remove_dir_all(host.path().join(POOL)).unwrap();
    rig.after(1).unwrap();
    rig.after(1).unwrap();
    assert!(rig.recorder.live().is_empty());

    pool(host.path());
    rig.after(60).unwrap();
    // without statistics of commits this time
    assert_eq!(rig.recorder.live().len(), 5);
}

fn port(host: &Path, device: &str, state: &str) {
    let dir = format!("sys/class/infiniband/{device}/ports/1");
    write_all(
        host,
        &dir,
        &[("state", state), ("rate", "100 Gb/sec (2X EDR)\n")],
    );
    write_all(
        host,
        &format!("{dir}/counters"),
        &[("port_rcv_data", "7\n"), ("port_xmit_data", "9\n")],
    );
    write(host, &format!("{dir}/hw_counters/out_of_buffer"), "4\n");
}

#[test]
fn infiniband_ports_come_and_go() {
    let host = TempDir::new().unwrap();
    port(host.path(), "mlx5_0", "4: ACTIVE\n");
    port(host.path(), "qib0", "1: DOWN\n");
    let mut rig = start("/sys/class/infiniband", &host);
    rig.collect().unwrap();
    let bytes = chart(&rig, "Infiniband.ib_cntbytes_mlx5_0-1");
    assert_eq!(bytes.variables["link_speed"], 100.0);
    let sent = bytes.dimension("Sent").unwrap();
    assert_eq!(
        (sent.value, sent.multiplier, sent.divisor),
        (Some(9), -16, 1000)
    );
    // a port that is down is not collected
    assert_eq!(rig.recorder.live().len(), 5);
    // a counter that is missing has no value, rather than zero
    let errors = chart(&rig, "Infiniband.ib_cnterrors_mlx5_0-1");
    assert_eq!(
        (errors.dimensions.len(), errors.value("link_downed")),
        (13, None)
    );
    assert_eq!(
        chart(&rig, "Infiniband.ib_hwcnterrors_mlx5_0-1").value("Drop missing buffer"),
        Some(4)
    );

    fs::remove_dir_all(host.path().join("sys/class/infiniband/mlx5_0")).unwrap();
    rig.after(30).unwrap();
    assert!(rig.recorder.live().is_empty());
    port(host.path(), "mlx5_0", "4: ACTIVE\n");
    rig.after(30).unwrap();
    assert_eq!(rig.recorder.live().len(), 5);
}

fn gpu(host: &Path, card: &str, id: &str, files: &[(&str, &str)]) {
    let dir = format!("sys/gpus/{card}/device");
    write_all(
        host,
        &dir,
        &[
            ("uevent", "DRIVER=amdgpu\n"),
            ("device", id),
            ("revision", "0x91\n"),
        ],
    );
    write_all(host, &dir, files);
    link(
        host,
        &format!("../../gpus/{card}"),
        &format!("sys/class/drm/{card}"),
    );
}

#[test]
fn drm_gives_up_what_it_cannot_read() {
    let host = TempDir::new().unwrap();
    gpu(
        host.path(),
        "card0",
        "0x15d8\n",
        &[
            ("gpu_busy_percent", "30\n"),
            ("pp_dpm_sclk", "0: 200Mhz\n1: 700Mhz *\n"),
            ("pp_dpm_mclk", "0: 96Mhz\n"),
            ("mem_info_vram_used", "25\n"),
            ("mem_info_vram_total", "100\n"),
        ],
    );
    gpu(
        host.path(),
        "card1",
        "0x9999\n",
        &[("mem_busy_percent", "3\n")],
    );
    let mut rig = start("/sys/class/drm", &host);
    rig.collect().unwrap();
    // the first of the two names of this id in the list
    let name = "AMD_Radeon_Vega_3_Graphics";
    assert_eq!(rig.recorder.live().len(), 6);
    let used = rig.recorder.live();
    assert!(used.contains(&"amdgpu.gpu_mem_utilization_unknown_AMD_GPU_card1".to_owned()));
    let clock = chart(&rig, &format!("amdgpu.gpu_clk_frequency_{name}_card0"));
    assert_eq!(clock.value("frequency"), Some(700));
    assert_eq!(
        clock.label("product_name"),
        Some("AMD Radeon Vega 3 Graphics")
    );
    let asleep = chart(&rig, &format!("amdgpu.gpu_mem_clk_frequency_{name}_card0"));
    assert_eq!(asleep.value("frequency"), Some(0));
    let share = chart(
        &rig,
        &format!("amdgpu.gpu_mem_vram_usage_perc_{name}_card0"),
    );
    assert_eq!(share.value("usage"), Some(2500));

    fs::remove_file(host.path().join("sys/gpus/card0/device/gpu_busy_percent")).unwrap();
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 5);
    fs::remove_dir_all(host.path().join("sys/gpus")).unwrap();
    assert!(matches!(rig.after(1), Err(Failure::Disable(_))));
    assert!(rig.recorder.live().is_empty());
}

#[test]
fn edac_shows_what_it_can_read() {
    let host = TempDir::new().unwrap();
    let mc = "sys/devices/system/edac/mc/mc0";
    write_all(
        host.path(),
        mc,
        &[
            ("ce_count", "1\n"),
            ("ue_count", "2\n"),
            ("mc_name", "controller\n"),
        ],
    );
    write_all(
        host.path(),
        &format!("{mc}/rank0"),
        &[("dimm_ce_count", "3\n"), ("size", "8\n")],
    );
    let mut rig = start("/sys/devices/system/edac/mc", &host);
    rig.collect().unwrap();
    let errors = chart(&rig, "mem.edac_mc0");
    assert_eq!(errors.label("mc_name"), Some("controller"));
    assert_eq!(
        (
            errors.value("uncorrectable"),
            errors.value("correctable_noinfo")
        ),
        (Some(2), None)
    );
    let dimm = chart(&rig, "mem.edac_mc0_rank0");
    assert_eq!(
        (dimm.value("correctable"), dimm.label("size")),
        (Some(3), Some("8"))
    );

    write(host.path(), &format!("{mc}/ce_count"), "");
    rig.after(1).unwrap();
    assert_eq!(chart(&rig, "mem.edac_mc0").value("correctable"), None);
    fs::remove_dir_all(host.path().join(mc)).unwrap();
    rig.after(1).unwrap();
    assert_eq!(chart(&rig, "mem.edac_mc0").updates, 2);
    write(host.path(), &format!("{mc}/ce_count"), "5\n");
    rig.after(1).unwrap();
    assert_eq!(chart(&rig, "mem.edac_mc0").value("correctable"), Some(5));
}

#[test]
fn pci_aer_is_off_until_asked() {
    let host = TempDir::new().unwrap();
    let port = "sys/devices/pci0000:00/0000:00:01.0";
    write_all(
        host.path(),
        port,
        &[
            ("aer_rootport_total_err_cor", "4\n"),
            ("aer_dev_fatal", "DLP 1\nTOTAL_ERR_FATAL 1\n"),
        ],
    );
    link(
        host.path(),
        "../../../bus/pci/drivers/pcieport",
        &format!("{port}/driver"),
    );
    let aer = module("/sys/devices/pci/aer");
    assert!(matches!(
        Rig::start(aer, host.path(), []),
        Err(Failure::Disable(_))
    ));

    let switches = "plugin:proc:/sys/class/pci/aer";
    let options = [
        (switches, "enable root ports", "yes"),
        (switches, "enable pci slots", "yes"),
    ];
    let mut rig = Rig::start(aer, host.path(), options).unwrap();
    rig.collect().unwrap();
    // ids are not sanitized by the daemon; the recorder does it as C does with these
    assert_eq!(rig.recorder.live().len(), 2);
    let charts = rig.recorder.charts();
    let slot = charts
        .values()
        .find(|c| c.context == "pci.aer_fatal")
        .unwrap();
    assert_eq!(slot.label("driver"), Some("pcieport"));
    assert_eq!(slot.label("device"), Some("pci0000:00/0000:00:01.0"));
    assert_eq!((slot.dimensions.len(), slot.value("DLP")), (1, Some(1)));

    // a kernel that knows one more error
    write(
        host.path(),
        &format!("{port}/aer_dev_fatal"),
        "DLP 2\nNew 3\n",
    );
    rig.after(1).unwrap();
    let charts = rig.recorder.charts();
    let slot = charts
        .values()
        .find(|c| c.context == "pci.aer_fatal")
        .unwrap();
    assert_eq!((slot.value("DLP"), slot.value("New")), (Some(2), Some(3)));
}

fn supply(host: &Path, name: &str, files: &[(&str, &str)]) {
    let dir = format!("sys/class/power_supply/{name}");
    write_all(host, &dir, files);
}

#[test]
fn power_supplies_come_and_go() {
    let host = TempDir::new().unwrap();
    let battery = [
        ("capacity", "87\n"),
        ("charge_full", "5000000\n"),
        ("charge_now", "4000000\n"),
    ];
    supply(host.path(), "BAT0", &battery);
    supply(host.path(), "AC", &[("online", "1\n")]);
    let options = [(
        "plugin:proc:/sys/class/power_supply",
        "battery charge",
        "yes",
    )];
    let mut rig = Rig::start(module("/sys/class/power_supply"), host.path(), options).unwrap();
    rig.collect().unwrap();
    assert_eq!(
        rig.recorder.live(),
        ["powersupply_capacity.BAT0", "powersupply_charge.BAT0"]
    );
    // a supply with a full charge and without an empty one has an empty one of zero
    assert_eq!(
        ids(&rig, "powersupply_charge.BAT0"),
        ["empty", "full", "now"]
    );
    assert_eq!(
        chart(&rig, "powersupply_charge.BAT0").value("empty"),
        Some(0)
    );

    // one property that cannot be read drops the whole supply
    fs::remove_file(host.path().join("sys/class/power_supply/BAT0/charge_now")).unwrap();
    rig.after(1).unwrap();
    assert!(rig.recorder.live().is_empty());
    rig.after(1).unwrap();
    assert_eq!(ids(&rig, "powersupply_charge.BAT0"), ["empty", "full"]);
    assert_eq!(rig.recorder.live().len(), 2);

    fs::remove_dir_all(host.path().join("sys/class/power_supply/BAT0")).unwrap();
    rig.after(1).unwrap();
    assert!(rig.recorder.live().is_empty());
    supply(host.path(), "BAT0", &battery);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 2);
    // an empty file says nothing
    write(host.path(), "sys/class/power_supply/BAT0/capacity", "");
    rig.after(1).unwrap();
    assert!(rig.recorder.live().is_empty());
}
