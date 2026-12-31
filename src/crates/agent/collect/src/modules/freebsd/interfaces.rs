// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces, and the rows of the Function `network-interfaces`.

use std::sync::Arc;

use nd_sys::freebsd::network::{self, Counters, Duplex, Family, Link, Media};
use nd_text::pattern::{PrefixMode, Separators, SimplePattern};

use super::freebsd_module;
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Dim, Env, Failure, Instance, Module, ModuleDef, Start,
    Switch, Table, Toggle, Value, Var, dim,
    network_interfaces::{Row, Traffic},
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    on_end: Some(|shared| {
        shared.network_interfaces.publish(&mut Vec::new());
    }),
    ..freebsd_module("getifaddrs", "getifaddrs", Start::Module(start))
};

/// What one sample knows of an interface.
#[derive(Clone, Copy)]
struct Sample {
    counters: Counters,
    /// The state of the link, unless the interface is switched off.
    operstate: Link,
    duplex: Duplex,
    /// Bits per second; only with a working link that has a known speed.
    speed: Option<u64>,
}

impl Sample {
    fn new(counters: Counters, is_up: bool, media: Option<Duplex>) -> Self {
        Self {
            counters,
            operstate: if is_up { counters.link } else { Link::Down },
            duplex: media.unwrap_or(Duplex::Unknown),
            speed: media.and_then(|_| Some(counters.baudrate).filter(|speed| *speed > 0)),
        }
    }
}

fn kilobits(sample: &Sample) -> Option<u64> {
    sample.speed.map(|bits| bits / 1000)
}

fn carrier(sample: &Sample, is_it: Link) -> Value {
    let link = sample.counters.link;
    Value::or_absent((link != Link::Unknown).then_some(link == is_it))
}

const fn on_demand(name: &'static str) -> Switch {
    Switch::OnDemand(name, Toggle::Auto)
}

static CHARTS: [ChartDef<Sample>; 10] = [
    ChartDef {
        type_id: "net",
        id: "{}",
        context: "net.net",
        family: "traffik",
        priority: 7000,
        title: "Bandwidth",
        units: "kilobits/s",
        switch: on_demand("bandwidth for all interfaces"),
        device_option: "bandwidth",
        dims: &[
            dim("received")
                .scale(8, 1000)
                .incremental(|s| s.counters.received_bytes.into()),
            dim("sent")
                .scale(-8, 1000)
                .incremental(|s| s.counters.sent_bytes.into()),
        ],
        vars: &[Var {
            name: "nic_speed_max",
            get: |s| Some(s.speed.map_or(f64::NAN, |bits| bits as f64 / 1000.0)),
        }],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "net_packets",
        id: "{}",
        context: "net.packets",
        family: "packets",
        priority: 7001,
        title: "Packets",
        units: "packets/s",
        switch: on_demand("packets for all interfaces"),
        device_option: "packets",
        dims: &[
            dim("received").incremental(|s| s.counters.received_packets.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|s| s.counters.sent_packets.into()),
            dim("multicast_received").incremental(|s| s.counters.received_multicast.into()),
            dim("multicast_sent")
                .scale(-1, 1)
                .incremental(|s| s.counters.sent_multicast.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_errors",
        id: "{}",
        context: "net.errors",
        family: "errors",
        priority: 7002,
        title: "Interface Errors",
        units: "errors/s",
        switch: on_demand("errors for all interfaces"),
        device_option: "errors",
        dims: &[
            dim("inbound").incremental(|s| s.counters.input_errors.into()),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|s| s.counters.output_errors.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_drops",
        id: "{}",
        context: "net.drops",
        family: "drops",
        priority: 7003,
        title: "Interface Drops",
        units: "drops/s",
        switch: on_demand("drops for all interfaces"),
        device_option: "drops",
        dims: &[
            dim("inbound").incremental(|s| s.counters.input_drops.into()),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|s| s.counters.output_drops.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_events",
        id: "{}",
        context: "net.events",
        family: "errors",
        priority: 7006,
        title: "Network Interface Events",
        units: "events/s",
        switch: on_demand("collisions for all interfaces"),
        device_option: "events",
        dims: &[dim("collisions")
            .scale(-1, 1)
            .incremental(|s| s.counters.collisions.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_speed",
        id: "{}",
        context: "net.speed",
        family: "net",
        priority: 7007,
        title: "Interface Speed",
        units: "kilobits/s",
        switch: on_demand("speed for all interfaces"),
        device_option: "speed",
        dims: &[dim("speed").absolute(|s| Value::or_absent(kilobits(s)))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_duplex",
        id: "{}",
        context: "net.duplex",
        family: "net",
        priority: 7008,
        title: "Interface Duplex State",
        units: "state",
        switch: on_demand("duplex for all interfaces"),
        device_option: "duplex",
        dims: &[
            dim("full").absolute(|s| (s.duplex == Duplex::Full).into()),
            dim("half").absolute(|s| (s.duplex == Duplex::Half).into()),
            dim("unknown").absolute(|s| (s.duplex == Duplex::Unknown).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_operstate",
        id: "{}",
        context: "net.operstate",
        family: "net",
        priority: 7009,
        title: "Interface Operational State",
        units: "state",
        switch: on_demand("operstate for all interfaces"),
        device_option: "operstate",
        dims: &[
            dim("up").absolute(|s| (s.operstate == Link::Up).into()),
            dim("down").absolute(|s| (s.operstate == Link::Down).into()),
            dim("unknown").absolute(|s| (s.operstate == Link::Unknown).into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_carrier",
        id: "{}",
        context: "net.carrier",
        family: "net",
        priority: 7010,
        title: "Interface Physical Link State",
        units: "state",
        switch: on_demand("carrier for all interfaces"),
        device_option: "carrier",
        dims: &[
            dim("up").absolute(|s| carrier(s, Link::Up)),
            dim("down").absolute(|s| carrier(s, Link::Down)),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_mtu",
        id: "{}",
        context: "net.mtu",
        family: "net",
        priority: 7011,
        title: "Interface MTU",
        units: "octets",
        switch: on_demand("mtu for all interfaces"),
        device_option: "mtu",
        dims: &[
            dim("mtu").absolute(|s| Value::or_absent(Some(s.counters.mtu).filter(|mtu| *mtu > 0)))
        ],
        ..ChartDef::LINE
    },
];

/// The counters of several interfaces or addresses together.
#[derive(Clone, Copy, Default)]
struct Total {
    received_bytes: u64,
    sent_bytes: u64,
    received_packets: u64,
    sent_packets: u64,
    received_multicast: u64,
    sent_multicast: u64,
}

impl Total {
    fn add(&mut self, of: &Counters) {
        for (sum, value) in [
            (&mut self.received_bytes, of.received_bytes),
            (&mut self.sent_bytes, of.sent_bytes),
            (&mut self.received_packets, of.received_packets),
            (&mut self.sent_packets, of.sent_packets),
            (&mut self.received_multicast, of.received_multicast),
            (&mut self.sent_multicast, of.sent_multicast),
        ] {
            *sum = sum.wrapping_add(value);
        }
    }
}

const OCTETS: &[Dim<Total>] = &[
    dim("InOctets")
        .named("received")
        .scale(8, 1000)
        .incremental(|t: &Total| t.received_bytes.into()),
    dim("OutOctets")
        .named("sent")
        .scale(-8, 1000)
        .incremental(|t: &Total| t.sent_bytes.into()),
];

/// The bandwidth of IPv4 and of physical interfaces.
const fn octets(id: &'static str, context: &'static str, title: &'static str) -> ChartDef<Total> {
    ChartDef {
        type_id: "system",
        id,
        context,
        family: "network",
        title,
        units: "kilobits/s",
        priority: 500,
        dims: OCTETS,
        ..ChartDef::AREA
    }
}

static NET: [ChartDef<Total>; 2] = [
    ChartDef {
        switch: on_demand("total bandwidth for physical interfaces"),
        ..octets("net", "system.net", "Network Traffic")
    },
    ChartDef {
        type_id: "system",
        id: "packets",
        context: "system.packets",
        family: "network",
        title: "Network Packets",
        units: "packets/s",
        priority: 7001,
        switch: on_demand("total packets for physical interfaces"),
        dims: &[
            dim("received").incremental(|t| t.received_packets.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|t| t.sent_packets.into()),
            dim("multicast_received").incremental(|t| t.received_multicast.into()),
            dim("multicast_sent")
                .scale(-1, 1)
                .incremental(|t| t.sent_multicast.into()),
        ],
        ..ChartDef::LINE
    },
];

static IPV4: [ChartDef<Total>; 1] = [ChartDef {
    switch: on_demand("total bandwidth for ipv4 interfaces"),
    ..octets("ipv4", "system.ipv4", "IPv4 Bandwidth")
}];

static IPV6: [ChartDef<Total>; 1] = [ChartDef {
    type_id: "system",
    id: "ipv6",
    context: "system.ipv6",
    family: "network",
    title: "IPv6 Bandwidth",
    units: "kilobits/s",
    priority: 502,
    switch: on_demand("total bandwidth for ipv6 interfaces"),
    dims: &[
        dim("received")
            .scale(8, 1000)
            .incremental(|t| t.received_bytes.into()),
        dim("sent")
            .scale(-8, 1000)
            .incremental(|t| t.sent_bytes.into()),
    ],
    ..ChartDef::AREA
}];

struct Interface {
    name: Arc<str>,
    enabled: bool,
    physical: bool,
    charts: Charts<Sample>,
    /// The last sample. There is none until the interface was charted.
    last: Option<Sample>,
    traffic: Arc<Traffic>,
    /// The generation of the charts that `traffic` reads.
    traffic_of: Option<u32>,
}

impl Device for Interface {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl Interface {
    fn update(&mut self, cx: &Cx<'_>, sample: Sample) {
        self.charts.update(cx, &sample);
        self.last = Some(sample);
        if self.traffic_of != Some(self.charts.generation()) {
            let of = |context, dimension| self.charts.reading(context, dimension);
            self.traffic = Arc::new(Traffic {
                received: of("net.net", "received"),
                sent: of("net.net", "sent"),
                packets_received: of("net.packets", "received"),
                packets_sent: of("net.packets", "sent"),
                multicast: of("net.packets", "multicast_received"),
                drops_inbound: of("net.drops", "inbound"),
                drops_outbound: of("net.drops", "outbound"),
            });
            self.traffic_of = Some(self.charts.generation());
        }
    }

    /// The row of the Function.
    fn row(&self) -> Option<Row> {
        let last = self.last.as_ref()?;
        Some(Row {
            name: self.name.clone(),
            // what is not in the setting for physical ones need not be virtual
            kind: if self.physical { "physical" } else { "unknown" },
            in_container: false,
            carrier: word(last.counters.link),
            operstate: word(last.operstate),
            duplex: match last.duplex {
                Duplex::Full => "full",
                Duplex::Half => "half",
                Duplex::Unknown => "unknown",
            },
            speed: last.speed.map(|bits| bits / 1_000_000),
            mtu: Some(last.counters.mtu.into()),
            traffic: self.traffic.clone(),
        })
    }
}

fn word(link: Link) -> &'static str {
    match link {
        Link::Up => "up",
        Link::Down => "down",
        Link::Unknown => "unknown",
    }
}

/// What decides about a new interface.
struct Rules {
    env: Env,
    enable_new: Toggle,
    excluded: SimplePattern,
    physical: SimplePattern,
    table: Table<Sample>,
}

impl Rules {
    fn interface(&self, name: &str) -> Interface {
        let options = self.env.options().device(name).only_if_set();
        let enabled = self.enable_new != Toggle::No && !self.excluded.matches(name);
        let physical = self.physical.matches(name);
        let instance = Instance::new(name)
            .label("device", name)
            .label("interface_type", if physical { "real" } else { "unknown" });
        Interface {
            name: name.into(),
            enabled: options.toggle("enabled", enabled.into()) != Toggle::No,
            physical,
            charts: self.table.for_device(&options).charts(instance),
            last: None,
            traffic: Arc::default(),
            traffic_of: None,
        }
    }
}

struct Interfaces {
    rules: Rules,
    media: Option<Media>,
    interfaces: Devices<String, Interface>,
    net: Charts<Total>,
    ipv4: Charts<Total>,
    ipv6: Charts<Total>,
    /// The memory of the rows of the Function.
    rows: Vec<Row>,
}

impl Module for Interfaces {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Self {
            rules,
            media,
            interfaces,
            net,
            ipv4,
            ipv6,
            rows,
        } = self;
        let (mut physical, mut of_ipv4, mut of_ipv6) =
            (Total::default(), Total::default(), Total::default());
        interfaces.scan(|interfaces| {
            network::interfaces(|entry| {
                let name = &*entry.name;
                match entry.family {
                    Family::Ipv4 => of_ipv4.add(&entry.counters),
                    Family::Ipv6 => of_ipv6.add(&entry.counters),
                    Family::Link => {
                        let interface = interfaces.visit(name, || rules.interface(name));
                        if interface.physical {
                            physical.add(&entry.counters);
                        }
                        if interface.enabled {
                            let media = media.as_ref().and_then(|media| media.active(name));
                            let sample = Sample::new(entry.counters, entry.is_up, media);
                            interface.update(cx, sample);
                        }
                    }
                }
            })
        })?;
        net.update(cx, &physical);
        ipv4.update(cx, &of_ipv4);
        ipv6.update(cx, &of_ipv6);
        rows.clear();
        rows.extend(
            interfaces
                .iter()
                .filter_map(|(_, interface)| interface.row()),
        );
        rules.env.shared().network_interfaces.publish(rows);
        Ok(())
    }
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let options = env.options();
    let enable_new = options.toggle("enable new interfaces detected at runtime", Toggle::Auto);
    let net = env.table(&NET);
    let ipv4 = env.table(&IPV4);
    let ipv6 = env.table(&IPV6);
    let table = env.table(&CHARTS);
    let pattern = |option, default| {
        let list = options.text(option, default);
        SimplePattern::new(&list, Separators::Whitespace, PrefixMode::Exact, true)
    };
    let excluded = pattern("disable by default interfaces matching", "lo*");
    let physical = pattern(
        "set physical interfaces for system.net",
        "igb* ix* cxl* em* ixl* ixlv* bge* ixgbe* vtnet* vmx* re* igc* dwc*",
    );
    if [&net, &ipv4, &ipv6].iter().all(|table| table.is_all_off()) && table.is_all_off() {
        return Err(Failure::disable("all charts are switched off"));
    }
    Ok(Box::new(Interfaces {
        media: Media::open()
            .inspect_err(|error| tracing::warn!("duplex and speed are unknown: {error}"))
            .ok(),
        interfaces: Devices::default(),
        net: net.charts(Instance::default()),
        ipv4: ipv4.charts(Instance::default()),
        ipv6: ipv6.charts(Instance::default()),
        rows: Vec::new(),
        rules: Rules {
            env: env.clone(),
            enable_new,
            excluded,
            physical,
            table,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rig;

    fn counters(link: Link, baudrate: u64) -> Counters {
        Counters {
            link,
            mtu: 1500,
            baudrate,
            received_bytes: 0,
            sent_bytes: 0,
            received_packets: 0,
            sent_packets: 0,
            received_multicast: 0,
            sent_multicast: 0,
            input_errors: 0,
            output_errors: 0,
            collisions: 0,
            input_drops: 0,
            output_drops: 0,
        }
    }

    #[test]
    fn speed_needs_a_working_link_and_a_switched_off_interface_is_down() {
        let with_media = Sample::new(counters(Link::Up, 10_000_000_000), true, Some(Duplex::Full));
        assert_eq!(kilobits(&with_media), Some(10_000_000));
        let without = Sample::new(counters(Link::Up, 10_000_000_000), false, None);
        assert_eq!(kilobits(&without), None);
        assert!(without.operstate == Link::Down && without.duplex == Duplex::Unknown);
    }

    #[test]
    fn the_interfaces_of_this_host() {
        let host = tempfile::tempdir().unwrap();
        let mut rig = Rig::start(&MODULE, host.path(), []).unwrap();
        rig.collect().unwrap();
        rig.after(1).unwrap();
        let charts = rig.recorder.charts();
        for id in ["system.net", "system.packets", "system.ipv4", "system.ipv6"] {
            assert!(charts.get(id).is_some(), "{id}");
        }
        // the loopback interface is switched off by default
        assert!(charts.get("net.lo0").is_none());
    }

    #[test]
    fn a_section_of_an_interface_switches_it_on() {
        let host = tempfile::tempdir().unwrap();
        let section = "plugin:freebsd:getifaddrs:lo0";
        let mut rig = Rig::start(&MODULE, host.path(), [(section, "enabled", "yes")]).unwrap();
        rig.collect().unwrap();
        let charts = rig.recorder.charts();
        let mtu = charts
            .get("net_mtu.lo0")
            .and_then(|chart| chart.value("mtu"));
        // 65535 from release 16 on
        assert!(matches!(mtu, Some(16384 | 65535)), "{mtu:?}");
    }
}
