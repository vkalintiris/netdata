// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::BTreeMap;

use nd_text::{JsonOptions, JsonWriter, sanitize};

use super::*;
use crate::STREAMING_COLUMNS;

/// `sysinfo.txt` is what a C program printed, linked with the objects of the daemon, after it filled a
/// `rrdhost_system_info` as `filled()` does and called each exporter of `rrdhost-system-info.c`.
const FROM_C: &str = include_str!("sysinfo.txt");

fn section(name: &str) -> Vec<&'static str> {
    FROM_C
        .lines()
        .skip_while(|line| line.strip_prefix("--") != Some(name))
        .skip(1)
        .take_while(|line| !line.starts_with("--"))
        .collect()
}

fn filled() -> SystemInfo {
    let mut info = SystemInfo::default();
    info.set_by_name(
        "NETDATA_HOST_OS_NAME",
        b"  Debian \t\"GNU\\Linux\"  \xc3\xa9 \xff x  ",
    );
    let skipped = [
        "NETDATA_HOST_OS_NAME",
        "NETDATA_HOST_OS_LABEL_NAME",
        "NETDATA_SYSTEM_VIRT_DETECTION",
        "NETDATA_CONTAINER_OS_ID",
    ];
    for (at, key) in SYSTEM_FIELDS
        .iter()
        .enumerate()
        .filter_map(|(at, d)| Some((at, d.key?)))
    {
        if !skipped.contains(&key) {
            assert!(info.set_by_name(key, format!("v{at} a&b=c \"q\" \u{e9}~")));
        }
    }
    info.set_by_name("NETDATA_CONTAINER_OS_ID", "");
    info.set_by_name("NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT", " 12x");
    info.set(SystemField::InstallType, Some("custom"));
    info.set_hardware(None, Some("Box 1"), Some(""), None);
    info.ml_capable = true;
    info.mc_version = 1;
    info
}

fn document(write: impl FnOnce(&mut JsonWriter)) -> String {
    let mut w = JsonWriter::new(JsonOptions::MINIFY);
    write(&mut w);
    String::from_utf8(w.finalize()).unwrap()
}

#[test]
fn the_table_is_in_the_order_of_the_fields() {
    for (at, description) in SYSTEM_FIELDS.iter().enumerate() {
        assert_eq!(description.field as usize, at);
    }
}

#[test]
fn exports_are_those_of_c() {
    let info = filled();
    assert_eq!(document(|w| info.to_json_v1(w)), section("v1")[0]);
    assert_eq!(document(|w| info.to_json_v2(w)), section("v2")[0]);

    let mut url = Vec::new();
    info.to_url_encode_stream(&mut url);
    assert_eq!(String::from_utf8(url).unwrap(), section("url")[0]);

    let stored: BTreeMap<_, _> = info
        .stored()
        .map(|(key, value)| (key, value.unwrap_or("(null)")))
        .collect();
    let from_c: BTreeMap<_, _> = section("stored")
        .iter()
        .map(|line| line.split_once('=').unwrap())
        .collect();
    assert_eq!(stored, from_c);

    let values = document(|w| {
        w.member_add_array("v");
        for column in &STREAMING_COLUMNS {
            w.add_array_item_string(info.get(column.field).unwrap_or(""));
        }
        w.array_close();
    });
    assert_eq!(values, section("streaming")[0]);

    let node = info.node_info();
    // " 12x" is not a number of CPUs
    assert_eq!((node.cpus, node.memory), (0, "v19 a&b=c \"q\" \u{e9}~"));
    let mut counted = info.clone();
    counted.set_by_name("NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT", "12");
    assert_eq!(counted.node_info().cpus, 12);
}

#[test]
fn labels_are_those_of_c() {
    let mut labels = BTreeMap::new();
    filled().to_labels(|name, value| {
        // as the label set stores it
        let value = sanitize::label_value(value, 801);
        labels.insert(name.to_string(), String::from_utf8(value).unwrap());
    });
    let from_c: BTreeMap<_, _> = section("labels")
        .iter()
        .map(|line| line.split_once('=').unwrap())
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    assert_eq!(labels, from_c);
}

#[test]
fn set_by_name_knows_its_names() {
    let mut info = SystemInfo::default();
    assert!(info.set_by_name("NETDATA_PROTOCOL_VERSION", "1.1"));
    assert!(!info.set_by_name("NETDATA_SYSTEM_OS_NAME", "x"));
    assert_eq!(info, SystemInfo::default());
    assert!(label_is_owned("_net_default_iface") && !label_is_owned("_stream_egress_iface"));
    assert!(label_is_runtime("_system_cores") && !label_is_runtime("_system_cpu_freq"));
    assert!(!label_is_runtime("_os_name"));
}

// the cases of `rrdhost_system_info_unittest()`
#[test]
fn labels_of_a_streamed_host_update_the_runtime_fields() {
    let mut info = SystemInfo::default();
    info.set_by_name("NETDATA_SYSTEM_TOTAL_RAM", "1024");
    info.set_by_name("NETDATA_SYSTEM_CPU_FREQ", "2000000000");
    let advertised = |name: &str| (name == "_system_ram_total").then(|| "4096".to_string());

    assert!(info.update_from_labels(advertised, advertised));
    assert_eq!(info.get(SystemField::HostRamTotal), Some("4096"));
    assert!(!info.update_from_labels(advertised, advertised));
    assert!(info.update_from_labels(advertised, |_| None));
    assert_eq!(info.get(SystemField::HostRamTotal), None);
    assert_eq!(info.get(SystemField::HostCpuFreq), Some("2000000000"));
}

#[test]
fn a_virtual_node_is_described_by_its_labels() {
    let labels = |name: &str| match name {
        "_os" => Some("Windows".to_string()),
        "_os_name" => Some("Server 2022".to_string()),
        "_system_l4t_version" => Some("36.5.0".to_string()),
        _ => None,
    };
    let info = SystemInfo::from_labels(labels);
    assert_eq!(info.hops, 1);
    assert_eq!(info.get(SystemField::HostOsName), Some("Microsoft Windows"));
    assert_eq!(info.get(SystemField::HostOsLabelName), Some("Server 2022"));
    assert_eq!(info.get(SystemField::HostL4tVersion), Some("36.5.0"));
}
