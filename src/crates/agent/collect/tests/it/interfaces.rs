// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces, wired and wireless, over files made here: containers, the Function, and charts that the C daemon
//! shows for the same files (`tools/compare_charts.py`).

use std::{fs, path::Path};

use nd_collect::{Label, Rig, modules::linux::ContainerInterface, register_network_interfaces};
use nd_functions::{Functions, Limits};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::host::{host, module, write};

fn list(host: &Path, names: &[&str]) {
    let mut text = String::from("Inter-|\n face |\n");
    for name in names {
        text += &format!("{name}: 1000000 2000 3 4 5 6 7 8 500000 1000 11 12 13 14 15 16\n");
    }
    write(host, "proc/1/net/dev", &text);
}

fn attributes(host: &Path, name: &str, values: &[(&str, &str)]) {
    for (file, value) in values {
        write(host, &format!("sys/class/net/{name}/{file}"), value);
    }
}

fn table(rig: &Rig) -> Value {
    let table = rig
        .setup
        .shared
        .network_interfaces
        .table("box", 1, 1_700_000_000);
    serde_json::from_slice(&table).unwrap()
}

#[test]
fn the_function_shows_what_was_charted() {
    let host = TempDir::new().unwrap();
    list(host.path(), &["lo", "eth0", "veth1"]);
    let up = [
        ("speed", "1000"),
        ("duplex", "full"),
        ("operstate", "up"),
        ("carrier", "1"),
        ("mtu", "1500"),
    ];
    attributes(host.path(), "eth0", &up);
    attributes(host.path(), "veth1", &up);
    write(host.path(), "sys/devices/virtual/net/veth1/mtu", "1500");
    let mut rig = Rig::start(module("/proc/net/dev"), host.path(), []).unwrap();
    assert_eq!(table(&rig)["data"], json!([]));
    rig.collect().unwrap();

    let first = table(&rig);
    for (member, value) in [
        ("hostname", json!("box")),
        ("status", json!(200)),
        ("type", json!("table")),
        ("update_every", json!(1)),
        ("expires", json!(1_700_000_001)),
        ("default_sort_column", json!("Total")),
        (
            "default_charts",
            json!([["Traffic", "Interface"], ["Traffic", "Type"]]),
        ),
    ] {
        assert_eq!(first[member], value, "{member}");
    }
    assert_eq!(first["columns"].as_object().unwrap().len(), 17);
    assert_eq!(first["columns"]["In"]["units"], "Mbit");
    assert_eq!(first["columns"]["In"]["summary"], "sum");
    // a recorder keeps the collected values times the factors, so these are not rates
    assert_eq!(first["columns"]["In"]["max"], 8000.0 / 1000.0);
    assert_eq!(
        first["data"],
        json!([[
            "eth0",
            "physical",
            "host",
            "up",
            "up",
            "full",
            1000,
            1500,
            8,
            4,
            12,
            2,
            1,
            0.008,
            4,
            12,
            {"severity": "warning"}
        ]])
    );

    // the virtual one comes after its delay; in a container it is seen from there
    let labels = vec![Label {
        name: "image".into(),
        value: "web".into(),
        kubernetes: false,
    }];
    let container =
        ContainerInterface::new("eth9".into(), "cgroup_web".into(), String::new(), labels);
    rig.setup.shared.interfaces.assign("veth1", container);
    rig.after(1).unwrap();
    let row = &table(&rig)["data"][1];
    assert_eq!(
        row.as_array().unwrap()[..3],
        [json!("veth1"), json!("virtual"), json!("cgroup")]
    );
    assert_eq!(row[8], 4.0);
    assert_eq!(row[9], 8.0);
    assert_eq!(row[14], 12.0);

    // a link that is down has no speed, and what cannot be read is unknown
    attributes(host.path(), "eth0", &[("carrier", "0"), ("speed", "0")]);
    fs::remove_file(host.path().join("sys/class/net/eth0/duplex")).unwrap();
    rig.after(1).unwrap();
    let row = &table(&rig)["data"][0];
    assert_eq!(
        (&row[3], &row[5], &row[6]),
        (&json!("down"), &json!("unknown"), &Value::Null)
    );

    list(host.path(), &["lo"]);
    rig.after(1).unwrap();
    assert_eq!(table(&rig)["data"], json!([]));
}

#[test]
fn a_container_that_is_told_again_keeps_its_charts() {
    let host = TempDir::new().unwrap();
    list(host.path(), &["veth1"]);
    let mut rig = Rig::start(module("/proc/net/dev"), host.path(), []).unwrap();
    let container = |type_id: &str, image: &str| {
        let labels = vec![Label {
            name: "image".into(),
            value: image.into(),
            kubernetes: false,
        }];
        ContainerInterface::new("eth0".into(), type_id.into(), String::new(), labels)
    };
    let interfaces = |rig: &Rig, told| rig.setup.shared.interfaces.assign("veth1", told);
    let first = container("cgroup_a", "one");
    interfaces(&rig, first.clone());
    rig.collect().unwrap();
    assert!(!first.traffic().0.is_nan());

    let again = container("cgroup_a", "two");
    interfaces(&rig, again.clone());
    rig.after(1).unwrap();
    let net = rig.recorder.chart("cgroup_a.net_eth0").unwrap();
    assert_eq!((net.updates, net.obsolete), (2, false));
    assert_eq!(net.label("image"), Some("two"));
    assert!(first.traffic().0.is_nan());
    assert!(!again.traffic().0.is_nan());

    // another container has to wait for this one to go
    interfaces(&rig, container("cgroup_b", "three"));
    rig.after(1).unwrap();
    assert!(!rig.recorder.chart("cgroup_a.net_eth0").unwrap().obsolete);
    assert!(rig.recorder.chart("cgroup_b.net_eth0").is_none());
    rig.setup.shared.interfaces.release([("veth1", &again)]);
    rig.after(1).unwrap();
    assert!(rig.recorder.chart("cgroup_a.net_eth0").unwrap().obsolete);
    assert!(!rig.recorder.chart("cgroup_b.net_eth0").unwrap().obsolete);
    assert!(again.traffic().0.is_nan());
}

#[test]
fn the_function_can_be_registered() {
    let host = TempDir::new().unwrap();
    list(host.path(), &[]);
    let rig = Rig::start(module("/proc/net/dev"), host.path(), []).unwrap();
    let functions = Functions::new(Limits::default());
    let of_host = functions.host(());
    assert!(register_network_interfaces(
        &of_host,
        &rig.setup,
        "box".into()
    ));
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
fn charts_of_the_interfaces_of_a_host() {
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
