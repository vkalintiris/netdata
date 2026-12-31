// SPDX-License-Identifier: GPL-3.0-or-later
#![cfg(target_os = "linux")]
//! Network interfaces beyond what a network namespace can show: containers, physical interfaces and the Function.

use std::{fs, path::Path};

use nd_base::Algorithm;
use nd_collect::{
    ChartDef, Cx, DimensionSpec, DynDim, Instance, Label, ModuleDef, Rig, Value as Sample, modules,
    modules::linux::ContainerInterface, register_network_interfaces,
};
use nd_functions::{Functions, Limits};
use serde_json::{Value, json};
use tempfile::TempDir;

fn net_dev() -> &'static ModuleDef {
    modules::ALL
        .iter()
        .find(|m| m.name == "/proc/net/dev")
        .unwrap()
}

fn write(host: &Path, path: &str, text: &str) {
    let path = host.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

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
    let mut rig = Rig::start(net_dev(), host.path(), []).unwrap();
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
    let mut rig = Rig::start(net_dev(), host.path(), []).unwrap();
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
fn the_function_is_registered_for_everybody() {
    let host = TempDir::new().unwrap();
    list(host.path(), &[]);
    let rig = Rig::start(net_dev(), host.path(), []).unwrap();
    let functions = Functions::new(Limits::default());
    let of_host = functions.host(());
    assert!(register_network_interfaces(
        &of_host,
        &rig.setup,
        "box".into()
    ));
}

static CLASSES: ChartDef<()> = ChartDef {
    type_id: "test",
    id: "classes",
    family: "test",
    title: "Classes",
    units: "classes",
    ..ChartDef::LINE
};

/// Enough dimensions that they are found by an index when their order changes.
#[test]
fn many_dynamic_dimensions_in_any_order() {
    let host = TempDir::new().unwrap();
    list(host.path(), &[]);
    let rig = Rig::start(net_dev(), host.path(), []).unwrap();
    let env = rig.setup.env(net_dev());
    let mut chart = env.dynamic(&CLASSES).chart(Instance::default());
    let ids: Vec<String> = (0..100).map(|at| at.to_string()).collect();
    let mut update = |order: &[usize]| {
        let cx = Cx {
            sink: &*rig.recorder,
            tick: rig.tick,
        };
        let dims = order.iter().map(|at| DynDim {
            spec: DimensionSpec {
                id: &ids[*at],
                name: "",
                algorithm: Algorithm::Absolute,
                multiplier: 1,
                divisor: 1,
                hidden: false,
            },
            value: Sample::Is(*at as i64),
        });
        chart.update(&cx, dims);
        let chart = rig.recorder.chart("test.classes").unwrap();
        for dim in &chart.dimensions {
            assert_eq!(dim.value, Some(dim.id.parse().unwrap()), "{}", dim.id);
        }
        chart.dimensions.len()
    };
    let all: Vec<usize> = (0..80).collect();
    assert_eq!(update(&all), 80);
    let backwards: Vec<usize> = (0..100).rev().collect();
    assert_eq!(update(&backwards), 100);
    // some go, and the places of the others change
    let odd: Vec<usize> = (0..100).filter(|at| at % 2 == 1).collect();
    assert_eq!(update(&odd), 50);
    assert_eq!(update(&backwards), 100);
}
