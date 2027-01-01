// SPDX-License-Identifier: GPL-3.0-or-later
//! The whole module over made-up counters and adapters.

use std::{io, path::Path};

use nd_collect_framework::{Recorded, perf::FakeObject};
use serde_json::{Value, json};

use super::{adapters::Adapter, *};
use crate::modules::windows::Rig;

/// Every chart of the protocols: id, family, title, priority and `id/name*multiplier=number of its counter`.
const OF_C: &[(&str, &str, &str, i32, &str)] = &[
    ("ipv4.packets", "packets", "IPv4 Packets", 5000, IP_PACKETS),
    ("ipv4.errors", "errors", "IPv4 Errors", 5050, IP_ERRORS),
    ("ipv6.packets", "packets", "IPv6 Packets", 6000, IP_PACKETS),
    ("ipv6.errors", "errors", "IPv6 Errors", 6005, IP_ERRORS),
    ("ipv4.tcppackets", "tcp", "IPv4 TCP Packets", 5170, PAIR),
    ("ipv6.tcppackets", "tcp6", "IPv6 TCP Packets", 6130, PAIR),
    ("ipv4.udppackets", "udp", "IPv4 UDP Packets", 5250, PAIR),
    ("ipv6.udppackets", "udp6", "IPv6 UDP Packets", 6205, PAIR),
    ("ipv4.icmp", "icmp", "IPv4 ICMP Packets", 5200, PAIR),
    ("ipv4.icmpmsg", "icmp", "IPv4 ICMP Packets", 5205, ICMP_V4),
    ("ipv6.icmp", "icmp6", "IPv6 ICMP Packets", 6145, PAIR),
    ("ipv6.icmpmsg", "icmp", "IPv6 ICMP Packets", 6146, ICMP_V6),
];
const PAIR: &str = "received=0 sent*-1=1";
const IP_PACKETS: &str = "received=0 sent*-1=1 forwarded*-1=2 delivered=3";
const IP_ERRORS: &str =
    "InDiscards=4 OutDiscards*-1=5 InHdrErrors=6 InAddrErrors=7 InUnknownProtos=8 OutNoRoutes*-1=9";
const ICMP_V6: &str = "InType0/InEchoReps=2 OutType0/OutEchoReps*-1=3 InType3/InDestUnreachs=4 \
    OutType3/OutDestUnreachs*-1=5 InType5/InRedirects=6 OutType5/OutRedirects*-1=7 InType8/InEchos=8 \
    OutType8/OutEchos*-1=9 InType11/InTimeExcds=10 OutType11/OutTimeExcds*-1=11 InType12/InParmProbs=12 \
    OutType12/OutParmProbs*-1=13";
const ICMP_V4: &str = "InType0/InEchoReps=2 OutType0/OutEchoReps*-1=3 InType3/InDestUnreachs=4 \
    OutType3/OutDestUnreachs*-1=5 InType5/InRedirects=6 OutType5/OutRedirects*-1=7 InType8/InEchos=8 \
    OutType8/OutEchos*-1=9 InType11/InTimeExcds=10 OutType11/OutTimeExcds*-1=11 InType12/InParmProbs=12 \
    OutType12/OutParmProbs*-1=13 InType13/InTimestamps=14 OutType13/OutTimestamps*-1=15 \
    InType14/InTimestampReps=16 OutType14/OutTimestampReps*-1=17";

/// The counters of each object hold their own place, from `first` on.
fn protocol(object: &'static nd_collect_framework::perf::Object, first: u64) -> FakeObject {
    let values: Vec<u64> = (first..).take(object.counters.len()).collect();
    FakeObject::new(object.name)
        .counters(object.counters)
        .row(&values)
}

fn protocols_of_machine() -> Vec<FakeObject> {
    protocols::objects()
        .map(|object| protocol(object, 0))
        .collect()
}

/// An interface: bytes in and out, packets in and out, bits per second; the other counters are 1.
fn interface(received: u64, sent: u64) -> [u64; 16] {
    let mut values = [1; 16];
    values[..5].copy_from_slice(&[received, sent, received / 100, sent / 100, 1_000_000_000]);
    values
}

fn interfaces(object: usize, list: &[(&str, u64, u64)]) -> FakeObject {
    let object = interfaces::OBJECTS[object];
    let empty = FakeObject::new(object.name).counters(object.counters);
    list.iter().fold(empty, |fake, (name, received, sent)| {
        fake.instance(name, &interface(*received, *sent))
    })
}
const REAL: usize = 0;
const VIRTUAL: usize = 1;

fn adapters() -> io::Result<Vec<Adapter>> {
    let adapter = |description: &str, friendly_name: &str, oper_status, mtu| Adapter {
        description: description.into(),
        friendly_name: friendly_name.into(),
        oper_status,
        mtu,
    };
    Ok(vec![
        adapter("Card (TM) #2", "Ethernet", 1, 1500),
        adapter("Switch port", "vEthernet (lab)", 2, 9000),
    ])
}

const CARD: &str = "Card [TM] _2";
const PORT: &str = "vEthernet [lab]";

fn rig(options: &[(&str, &str, &str)]) -> Rig {
    Rig::start_with(&MODULE, Path::new(""), options.iter().copied(), |env| {
        Ok(Box::new(Network::new(env, adapters)))
    })
    .unwrap()
}

fn shape(chart: &Recorded) -> String {
    let dimension = |d: &nd_collect_framework::RecordedDimension| {
        let name = if d.name == d.id {
            String::new()
        } else {
            format!("/{}", d.name)
        };
        let factor = if d.multiplier == 1 {
            String::new()
        } else {
            format!("*{}", d.multiplier)
        };
        format!("{}{name}{factor}={}", d.id, d.value.unwrap())
    };
    let all: Vec<_> = chart.dimensions.iter().map(dimension).collect();
    all.join(" ")
}

#[test]
fn protocols_have_the_charts_of_c() {
    let mut rig = rig(&[]);
    rig.setup.shared.machine.set(protocols_of_machine());
    rig.collect().unwrap();
    for (id, family, title, priority, dimensions) in OF_C {
        let chart = rig.recorder.chart(id).unwrap();
        let found = (&*chart.family, &*chart.title, chart.priority, shape(&chart));
        let expected = (*family, *title, *priority, (*dimensions).to_owned());
        assert_eq!(found, expected, "{id}");
        assert_eq!((&*chart.context, &*chart.units), (*id, "packets/s"));
        assert_eq!(chart.module, "PerflibNetwork");
    }
    // both versions of TCP together
    let tcp = rig.recorder.chart("ip.tcppackets").unwrap();
    assert_eq!(
        (tcp.priority, shape(&tcp)),
        (4200, "received=0 sent*-1=2".to_owned())
    );
    assert_eq!(rig.recorder.live().len(), OF_C.len() + 1);
}

#[test]
fn the_sum_of_tcp_needs_both_versions() {
    let mut rig = rig(&[]);
    let mut machine = protocols_of_machine();
    rig.setup.shared.machine.set(machine.clone());
    rig.collect().unwrap();

    // TCPv6 is the fourth object
    machine.remove(3);
    rig.setup.shared.machine.set(machine);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.chart("ip.tcppackets").unwrap().updates, 1);
    assert_eq!(rig.recorder.chart("ipv4.tcppackets").unwrap().updates, 2);
    let gone = rig.recorder.chart("ipv6.tcppackets").unwrap();
    assert_eq!((gone.updates, gone.obsolete), (1, false));
}

#[test]
fn an_interface_has_charts_from_its_first_traffic_until_it_goes() {
    let mut rig = rig(&[]);
    let setup = rig.setup.clone();
    let real = |list| setup.shared.machine.set([interfaces(REAL, list)]);
    real(&[(CARD, 5000, 300), ("Quiet", 0, 0), ("_Total", 5000, 300)]);
    rig.collect().unwrap();

    let net = rig.recorder.chart(&format!("net.{CARD}")).unwrap();
    assert_eq!(
        (&*net.context, &*net.family, net.priority),
        ("net.net", CARD, 7000)
    );
    assert_eq!(shape(&net), "received*8=5000 sent*-8=300");
    assert_eq!(net.label("device"), Some(CARD));
    assert_eq!(net.label("interface_type"), Some("real"));
    assert_eq!(net.variables["nic_speed_max"], 1_000_000.0);
    let mut of_card: Vec<_> = rig
        .recorder
        .live()
        .into_iter()
        .filter_map(|id| rig.recorder.chart(&id))
        .filter(|chart| chart.family == CARD)
        .map(|chart| (chart.priority, chart.context))
        .collect();
    let contexts = [
        "net",
        "packets",
        "speed",
        "errors",
        "drops",
        "unknown_protocol_packets",
        "queue_length",
        "rsc_connections",
        "rsc_packets",
        "rsc_exceptions",
        "rsc_average_packet_size",
        "chimney_connections",
    ];
    let priorities = [
        7000, 7001, 7002, 7003, 7004, 7011, 7005, 7006, 7007, 7008, 7009, 7010,
    ];
    let mut expected: Vec<_> = priorities
        .into_iter()
        .zip(contexts.map(|context| format!("net.{context}")))
        .collect();
    expected.sort();
    of_card.sort();
    assert_eq!(of_card, expected);
    assert!(rig.recorder.chart("net.Quiet").is_none());
    let system = rig.recorder.chart("system.net").unwrap();
    assert_eq!(
        (system.priority, shape(&system)),
        (500, "received*8=5000 sent*-8=300".to_owned())
    );

    // the quiet one moves; another comes: no burst in the sum
    real(&[(CARD, 6000, 400), ("Quiet", 10, 0), ("New", 7, 7)]);
    rig.after(1).unwrap();
    assert!(rig.recorder.chart("net.Quiet").is_some());
    let system = rig.recorder.chart("system.net").unwrap();
    // the first tick, too, is a new set
    assert_eq!(system.restarts, 2);
    assert_eq!(system.value("received"), Some(6017));

    real(&[(CARD, 6100, 400), ("New", 8, 8)]);
    rig.after(1).unwrap();
    assert!(!rig.recorder.live().contains(&"net.Quiet".to_owned()));
    assert_eq!(rig.recorder.chart("system.net").unwrap().restarts, 3);

    real(&[(CARD, 6200, 500), ("New", 9, 9)]);
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.chart("system.net").unwrap().restarts, 3);

    // without the object nothing ends
    rig.setup.shared.machine.set([]);
    rig.after(1).unwrap();
    let net = rig.recorder.chart(&format!("net.{CARD}")).unwrap();
    assert_eq!((net.updates, net.obsolete), (4, false));
}

#[test]
fn what_only_the_adapters_have_is_virtual() {
    let mut rig = rig(&[]);
    rig.setup.shared.machine.set([
        interfaces(REAL, &[(CARD, 100, 100)]),
        interfaces(VIRTUAL, &[(CARD, 100, 100), (PORT, 900, 900)]),
    ]);
    rig.collect().unwrap();

    let kind = |name: &str| {
        let chart = rig.recorder.chart(&format!("net.{name}")).unwrap();
        chart.label("interface_type").unwrap().to_owned()
    };
    assert_eq!((kind(CARD), kind(PORT)), ("real".into(), "virtual".into()));
    assert_eq!(
        rig.recorder.chart("system.net").unwrap().value("received"),
        Some(100)
    );
}

#[test]
fn the_user_may_leave_out_interfaces_which_still_count() {
    let section = "plugin:windows:PerflibNetwork";
    let mut rig = rig(&[(section, "disable by default interfaces matching", "Card*")]);
    rig.setup
        .shared
        .machine
        .set([interfaces(REAL, &[(CARD, 100, 100)])]);
    rig.collect().unwrap();
    assert_eq!(rig.recorder.live(), ["system.net"]);
    let table = rig.setup.shared.network_interfaces.table("here", 1, 0);
    let table: Value = serde_json::from_slice(&table).unwrap();
    assert_eq!(table["data"], json!([]));
}

/// The adapters that Windows Server 2022 gives: description, friendly name, `IF_OPER_STATUS` and MTU.
const RECORDED: [(&str, &str, i32, u32); 5] = [
    ("Red Hat VirtIO Ethernet Adapter", "Ethernet", 1, 1500),
    (
        "Microsoft Kernel Debug Network Adapter",
        "Ethernet (Kernel Debugger)",
        6,
        0,
    ),
    (
        "Teredo Tunneling Pseudo-Interface",
        "Teredo Tunneling Pseudo-Interface",
        6,
        0,
    ),
    (
        "Microsoft IP-HTTPS Platform Interface",
        "Microsoft IP-HTTPS Platform Interface",
        6,
        0,
    ),
    ("6to4 Adapter", "6to4 Adapter", 6, 0),
];

fn recorded() -> io::Result<Vec<Adapter>> {
    let adapter =
        |(description, friendly_name, oper_status, mtu): (&str, &str, i32, u32)| Adapter {
            description: description.into(),
            friendly_name: friendly_name.into(),
            oper_status,
            mtu,
        };
    Ok(RECORDED.into_iter().map(adapter).collect())
}

/// One column as `buffer_rrdf_table_add_field()` of C writes it.
#[allow(clippy::too_many_arguments)]
fn column(
    index: u32,
    name: &str,
    kind: &str,
    visual: &str,
    (transform, decimals): (&str, u32),
    units: Option<&str>,
    (sort, summary, filter): (&str, &str, &str),
    (unique, visible, sticky): (bool, bool, bool),
) -> Value {
    let mut column = json!({
        "index": index, "unique_key": unique, "name": name, "visible": visible, "type": kind,
        "visualization": visual,
        "value_options": {"transform": transform, "decimal_points": decimals, "default_value": null},
        "sort": sort, "sortable": true, "sticky": sticky, "summary": summary, "filter": filter,
        "full_width": false, "wrap": false, "default_expanded_filter": false,
    });
    if let Some(units) = units {
        column["units"] = units.into();
        column["value_options"]["units"] = units.into();
    }
    column
}

fn text(index: u32, name: &str, unique: bool, visible: bool, sticky: bool) -> Value {
    let how = ("ascending", "count", "multiselect");
    let options = (unique, visible, sticky);
    column(
        index,
        name,
        "string",
        "value",
        ("none", 0),
        None,
        how,
        options,
    )
}

/// `Speed` and `MTU`.
fn number(index: u32, name: &str, units: &str, max: Option<f64>) -> Value {
    let how = ("descending", "count", "none");
    let (kind, options) = ("bar-with-integer", (false, true, false));
    let units = Some(units);
    let mut column = column(
        index,
        name,
        kind,
        "value",
        ("number", 0),
        units,
        how,
        options,
    );
    if let Some(max) = max {
        column["max"] = json!(max as u64);
    }
    column
}

fn bar(index: u32, name: &str, units: &str, max: Option<Value>, visible: bool) -> Value {
    let how = ("descending", "sum", "none");
    let (kind, options) = ("bar-with-integer", (false, visible, false));
    let units = Some(units);
    let mut column = column(index, name, kind, "bar", ("number", 2), units, how, options);
    if let Some(max) = max {
        column["max"] = max;
    }
    column
}

fn answer(rig: &Rig) -> Value {
    let table = rig.setup.shared.network_interfaces.table("here", 5, 0);
    serde_json::from_slice(&table).unwrap()
}

#[test]
fn the_function_answers_as_c_does_on_windows() {
    let mut rig = Rig::start_with(&MODULE, Path::new(""), [], |env| {
        Ok(Box::new(Network::new(env, recorded)))
    })
    .unwrap();
    let card = RECORDED[0].0;
    let others: Vec<_> = RECORDED.iter().map(|a| (a.0, 0, 0)).collect();
    rig.setup.shared.machine.set([
        interfaces(REAL, &[(card, 1_000_000, 2000)]),
        interfaces(VIRTUAL, &others),
    ]);
    rig.collect().unwrap();

    // the recorder keeps the sample times the factors in place of a rate
    let mut rows = vec![json!([
        card, "physical", "host", null, "up", null, 1000, 1500, 8, 0.016, 8.016, 10, 0.02, null, 1,
        1, "Ethernet", {"severity": "warning"}
    ])];
    rows.extend(RECORDED[1..].iter().map(|(name, friendly, ..)| {
        json!([
            name,
            "virtual",
            "host",
            null,
            "notpresent",
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            friendly,
            {}
        ])
    }));
    let mut row_options = column(
        17,
        "rowOptions",
        "none",
        "rowOptions",
        ("none", 0),
        None,
        ("ascending", "count", "none"),
        (false, false, false),
    );
    row_options["sortable"] = false.into();
    row_options["dummy"] = true.into();
    let stacked = |name: &str, columns: [&str; 2]| json!({"name": name, "type": "stacked-bar", "columns": columns});
    let max = |value: f64| Some(json!(value));
    let whole = |value: u32| Some(json!(value));
    let expected = json!({
        "hostname": "here",
        "status": 200,
        "type": "table",
        "update_every": 1,
        "has_history": false,
        "help": "Shows current Windows network interface traffic, packets, drops, and operational state.",
        "data": rows,
        "columns": {
            "Interface": text(0, "Network Interface Name", true, true, true),
            "Type": text(1, "Network Interface Type", true, true, false),
            "UsedBy": text(2, "Interface owner", true, true, false),
            "PhState": text(3, "Physical carrier state, if available", true, false, false),
            "OpState": text(4, "Operational state", true, true, false),
            "Duplex": text(5, "Duplex mode, if available", true, false, false),
            "Speed": number(6, "Link speed", "Mbit/s", Some(1000.0)),
            "MTU": number(7, "Maximum transmission unit", "Octets", None),
            "In": bar(8, "Traffic received", "Mbit/s", whole(8), true),
            "Out": bar(9, "Traffic sent", "Mbit/s", max(0.016), true),
            "Total": bar(10, "Traffic received and sent", "Mbit/s", max(8.016), false),
            "PktsIn": bar(11, "Received packets", "Kpps", whole(10), true),
            "PktsOut": bar(12, "Sent packets", "Kpps", max(0.02), true),
            "McastIn": bar(13, "Multicast received packets, if available", "Kpps", None, false),
            "DropsIn": bar(14, "Dropped inbound packets", "Drops", whole(1), true),
            "DropsOut": bar(15, "Dropped outbound packets", "Drops", whole(1), true),
            "FriendlyName": text(16, "Windows adapter friendly name", false, true, false),
            "rowOptions": row_options,
        },
        "default_sort_column": "Total",
        "charts": {
            "Traffic": stacked("Traffic", ["In", "Out"]),
            "Packets": stacked("Packets", ["PktsIn", "PktsOut"]),
            "Drops": stacked("Drops", ["DropsIn", "DropsOut"]),
        },
        "default_charts": [["Traffic", "Interface"]],
        "group_by": {"Type": {"name": "Type", "columns": ["Type"]}},
        "expires": 1,
    });
    let found = answer(&rig);
    // part by part, so that a difference can be read
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(&found[key], value, "{key}");
    }
    assert_eq!(found, expected);

    // without the object the rows stay, without numbers and without a severity
    rig.setup.shared.machine.set([]);
    rig.after(1).unwrap();
    let found = answer(&rig);
    assert_eq!(found["data"].as_array().unwrap().len(), 5);
    assert_eq!(
        found["data"][0],
        json!([
            card,
            "physical",
            "host",
            null,
            "up",
            null,
            null,
            1500,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            "Ethernet",
            {}
        ])
    );
}

#[test]
fn an_adapter_is_found_by_its_description_then_by_its_friendly_name() {
    let all = adapters().unwrap();
    let mtu = |adapters: &[Adapter], name| adapters::find(adapters, name).map(|a| a.mtu);
    assert_eq!(mtu(&all, CARD), Some(1500));
    assert_eq!(mtu(&all, PORT), Some(9000));
    assert_eq!(mtu(&all, "Card (TM) #2"), None);
    // either of two could be it
    let twice = [all.clone(), all].concat();
    assert_eq!(mtu(&twice, CARD), None);
    assert_eq!(mtu(&twice, PORT), None);
    assert_eq!(adapters::oper_state(7), "lowerlayerdown");
    assert_eq!(adapters::oper_state(0), "");
}
