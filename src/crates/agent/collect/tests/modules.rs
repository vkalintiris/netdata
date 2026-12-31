// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(target_os = "linux")]
//! The four modules over files made here. The expected charts are those that the C daemon shows for the same files
//! (`tools/compare_charts.py`).

use std::{fs, path::Path};

use nd_collect::modules::linux::ContainerInterface;
use nd_collect::{Failure, Label, ModuleDef, Rig, modules};
use tempfile::TempDir;

fn module(name: &str) -> &'static ModuleDef {
    modules::ALL.iter().find(|m| m.name == name).unwrap()
}

fn host(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    for (path, text) in files {
        write(dir.path(), path, text);
    }
    dir
}

fn write(host: &Path, path: &str, text: &str) {
    let path = host.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn file_nr() {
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

const WIRELESS: &str = "\
Inter-| sta-|   Quality        |   Discarded packets               | Missed | WE
 face | tus | link level noise |  nwid  crypt   frag  retry   misc | beacon | 22
 wlan0: 0000   54.  -56.  -256        0      1      2      3      4        5
wlp2s0: 0001   70.  -40.  -95.        7      0      0      9      1        0
";

#[test]
fn wireless_devices_come_and_go() {
    let host = host(&[("proc/net/wireless", WIRELESS)]);
    let options = [(
        "plugin:proc:/proc/net/wireless",
        "discarded packets for all interfaces",
        "no",
    )];
    let mut rig = Rig::start(module("/proc/net/wireless"), host.path(), options).unwrap();
    rig.collect().unwrap();
    assert_eq!(rig.recorder.live().len(), 10);
    let level = rig.recorder.chart("wireless.wlan0_signal_level").unwrap();
    assert_eq!(level.value("signal_level"), Some(-56));
    assert_eq!(level.family, "wlan0");
    assert_eq!(level.label("device"), Some("wlan0"));

    let without: String = WIRELESS.lines().take(3).map(|l| format!("{l}\n")).collect();
    write(host.path(), "proc/net/wireless", &without);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 5);
    write(host.path(), "proc/net/wireless", WIRELESS);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 10);
}

#[test]
fn the_status_of_a_wireless_device_is_in_hexadecimal() {
    let text = WIRELESS.replace("wlan0: 0000", "wlan0: 001a");
    let host = host(&[("proc/net/wireless", &text)]);
    let mut rig = Rig::start(module("/proc/net/wireless"), host.path(), []).unwrap();
    rig.collect().unwrap();
    let status = rig.recorder.chart("wireless.wlan0_status").unwrap();
    assert_eq!(status.value("status"), Some(26));
}

const HEADER: &str = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
";

fn interfaces(names: &[&str]) -> String {
    let line = |name| format!("{name:>6}: 100 2 3 4 5 6 7 8 900 10 11 12 13 14 15 16\n");
    HEADER.to_owned() + &names.iter().map(line).collect::<String>()
}

fn network() -> TempDir {
    let all = interfaces(&["lo", "eth0", "veth1"]);
    let host = host(&[
        ("proc/1/net/dev", &all),
        ("sys/devices/virtual/net/veth1/mtu", "1500\n"),
    ]);
    for (name, speed) in [("eth0", "1000"), ("veth1", "10000")] {
        for (file, text) in [
            ("speed", speed),
            ("duplex", "full"),
            ("operstate", "up"),
            ("carrier", "1"),
            ("mtu", "1500"),
        ] {
            write(host.path(), &format!("sys/class/net/{name}/{file}"), text);
        }
    }
    host
}

#[test]
fn network_interfaces() {
    let host = network();
    let mut rig = Rig::start(module("/proc/net/dev"), host.path(), []).unwrap();
    rig.collect().unwrap();
    let kinds = [
        "net",
        "net_packets",
        "net_errors",
        "net_drops",
        "net_fifo",
        "net_events",
        "net_speed",
        "net_duplex",
        "net_operstate",
        "net_carrier",
        "net_mtu",
    ];
    let mut expected: Vec<String> = kinds.iter().map(|kind| format!("{kind}.eth0")).collect();
    expected.push("system.net".into());
    expected.sort();
    assert_eq!(rig.recorder.live(), expected);

    let get = |chart: &str, dimension: &str| rig.recorder.chart(chart).unwrap().value(dimension);
    assert_eq!(get("net.eth0", "received"), Some(100));
    assert_eq!(get("net.eth0", "sent"), Some(900));
    assert_eq!(get("net_packets.eth0", "multicast"), Some(8));
    assert_eq!(get("net_events.eth0", "frames"), Some(6));
    assert_eq!(get("net_events.eth0", "carrier"), Some(15));
    assert_eq!(get("net_speed.eth0", "speed"), Some(1_000_000));
    assert_eq!(get("net_duplex.eth0", "full"), Some(1));
    assert_eq!(get("net_operstate.eth0", "up"), Some(1));
    assert_eq!(get("net_carrier.eth0", "down"), Some(0));
    // the loopback is off and the virtual one does not count
    assert_eq!(get("system.net", "InOctets"), Some(100));
    let net = rig.recorder.chart("net.eth0").unwrap();
    assert_eq!(net.variables["nic_speed_max"], 1_000_000.0);
    assert_eq!(net.label("interface_type"), Some("real"));

    // a virtual interface waits, since it may belong to a container
    rig.after(39).unwrap();
    assert!(rig.recorder.chart("net.veth1").is_none());
    rig.after(1).unwrap();
    let net = rig.recorder.chart("net.veth1").unwrap();
    assert_eq!(net.label("interface_type"), Some("virtual"));
    assert!(net.variables["nic_speed_max"].is_nan());
    assert!(rig.recorder.chart("net_speed.veth1").is_none());

    write(host.path(), "proc/1/net/dev", &interfaces(&["eth0"]));
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live(), expected);
}

#[test]
fn an_interface_moves_into_its_container() {
    let host = network();
    let mut rig = Rig::start(module("/proc/net/dev"), host.path(), []).unwrap();
    let label = Label {
        name: "image".into(),
        value: "web:1".into(),
        kubernetes: false,
    };
    let container = ContainerInterface::new(
        "eth0".into(),
        "cgroup_web".into(),
        "k8s.".into(),
        vec![label],
    );
    rig.collect().unwrap();
    assert!(container.traffic().0.is_nan());
    let all = &rig.setup.shared.interfaces;
    all.assign("veth1", container.clone());
    rig.after(1).unwrap();
    assert!(rig.recorder.chart("net.veth1").is_none());

    // what the host received is what the container sent
    let net = rig.recorder.chart("cgroup_web.net_eth0").unwrap();
    assert_eq!(
        (net.value("received"), net.value("sent")),
        (Some(900), Some(100))
    );
    assert_eq!((&*net.context, &*net.family), ("k8s.cgroup.net_net", "net"));
    assert_eq!(net.priority, 43000);
    assert_eq!(net.label("image"), Some("web:1"));
    assert_eq!(net.label("container_device"), Some("eth0"));
    assert_eq!(net.label("device"), Some("veth1"));
    let packets = rig.recorder.chart("cgroup_web.net_packets_eth0").unwrap();
    assert_eq!(packets.value("multicast"), Some(8));
    assert_eq!(container.traffic(), (7.2, 0.8));

    // it stays there without its container, until it is gone
    rig.setup.shared.interfaces.release([("veth1", &container)]);
    rig.after(1).unwrap();
    assert!(!rig.recorder.chart("cgroup_web.net_eth0").unwrap().obsolete);
    write(host.path(), "proc/1/net/dev", &interfaces(&["eth0"]));
    rig.after(1).unwrap();
    assert!(rig.recorder.chart("cgroup_web.net_eth0").unwrap().obsolete);
    assert!(container.traffic().0.is_nan());
}

#[test]
fn options_of_one_interface() {
    let host = network();
    let section = |name: &str| format!("plugin:proc:/proc/net/dev:{name}");
    let (lo, eth0) = (section("lo"), section("eth0"));
    let options = [
        (&*lo, "enabled", "yes"),
        (&*eth0, "bandwidth", "no"),
        (&*eth0, "compressed", "yes"),
    ];
    let mut rig = Rig::start(module("/proc/net/dev"), host.path(), options).unwrap();
    rig.collect().unwrap();
    let live = rig.recorder.live();
    assert!(live.contains(&"net.lo".into()));
    assert!(!live.contains(&"net.eth0".into()));
    assert!(!live.contains(&"net_speed.eth0".into()));
    assert!(live.contains(&"net_compressed.eth0".into()));
    // devices register nothing
    assert_eq!(rig.options.section(&eth0).len(), 2);
    assert!(rig.options.section(&section("veth1")).is_empty());
}
