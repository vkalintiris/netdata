// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/dev`: network interfaces. One that belongs to a container is shown among the charts of the container, from
//! its side: what the host receives is what the container sent.

use std::{sync::Arc, time::Duration};

use nd_text::pattern::{PrefixMode, Separators as PatternSeparators, SimplePattern};

use crate::{
    Attribute, ChartDef, Charts, ContainerInterface, Cx, Device, Devices, Env, Failure, Instance,
    KeptFile, Module, ModuleDef, Reading, Separators, Start, Switch, Table, Toggle, Value, Var,
    dim, number,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    thread: "P[proc netdev]",
    ..ModuleDef::proc("/proc/net/dev", "netdev", Start::Module(start))
};

/// A counter for each direction.
#[derive(Clone, Copy, Default)]
struct Pair {
    received: u64,
    sent: u64,
}

impl Pair {
    fn new(received: &str, sent: &str) -> Self {
        Self {
            received: number(received),
            sent: number(sent),
        }
    }
    fn seen_from_inside(self) -> Self {
        Self {
            received: self.sent,
            sent: self.received,
        }
    }
}

/// One interface. What is None does not exist for it.
#[derive(Clone, Copy, Default)]
struct Sample {
    bytes: Pair,
    packets: Pair,
    errors: Pair,
    drops: Pair,
    fifo: Pair,
    compressed: Pair,
    multicast: u64,
    frames: u64,
    collisions: u64,
    carrier_losses: u64,
    /// Megabits per second.
    speed: Option<u64>,
    /// The first letter of the word.
    duplex: Option<u8>,
    operstate: Option<Operstate>,
    carrier: Option<bool>,
    mtu: Option<u64>,
}

impl Sample {
    fn seen_from_inside(self) -> Self {
        Self {
            bytes: self.bytes.seen_from_inside(),
            packets: self.packets.seen_from_inside(),
            errors: self.errors.seen_from_inside(),
            drops: self.drops.seen_from_inside(),
            fifo: self.fifo.seen_from_inside(),
            compressed: self.compressed.seen_from_inside(),
            ..self
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operstate {
    Up,
    Down,
    NotPresent,
    LowerLayerDown,
    Testing,
    Dormant,
    Unknown,
}

impl Operstate {
    fn new(word: &str) -> Self {
        match word {
            "up" => Self::Up,
            "down" => Self::Down,
            "notpresent" => Self::NotPresent,
            "lowerlayerdown" => Self::LowerLayerDown,
            "testing" => Self::Testing,
            "dormant" => Self::Dormant,
            _ => Self::Unknown,
        }
    }
}

fn is(sample: &Sample, state: Operstate) -> Value {
    Value::or_absent(sample.operstate.map(|now| now == state))
}
fn duplex(sample: &Sample, is_it: fn(u8) -> bool) -> Value {
    Value::or_absent(sample.duplex.map(is_it))
}
const fn kilobits(megabits: u64) -> u64 {
    megabits.saturating_mul(1000)
}

const HOST: [ChartDef<Sample>; 12] = [
    ChartDef {
        type_id: "net",
        id: "{}",
        context: "net.net",
        family: "{}",
        priority: 7000,
        title: "Bandwidth",
        units: "kilobits/s",
        device_option: "bandwidth",
        dims: &[
            dim("received")
                .scale(8, 1000)
                .incremental(|s| s.bytes.received.into()),
            dim("sent")
                .scale(-8, 1000)
                .incremental(|s| s.bytes.sent.into()),
        ],
        vars: &[Var {
            name: "nic_speed_max",
            get: |s| Some(s.speed.map_or(f64::NAN, |speed| kilobits(speed) as f64)),
        }],
        ..ChartDef::AREA
    },
    ChartDef {
        type_id: "net_packets",
        id: "{}",
        context: "net.packets",
        family: "{}",
        priority: 7001,
        title: "Packets",
        units: "packets/s",
        device_option: "packets",
        dims: &[
            dim("received").incremental(|s| s.packets.received.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|s| s.packets.sent.into()),
            dim("multicast").incremental(|s| s.multicast.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_errors",
        id: "{}",
        context: "net.errors",
        family: "{}",
        priority: 7002,
        title: "Interface Errors",
        units: "errors/s",
        device_option: "errors",
        dims: &[
            dim("inbound").incremental(|s| s.errors.received.into()),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|s| s.errors.sent.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_drops",
        id: "{}",
        context: "net.drops",
        family: "{}",
        priority: 7003,
        title: "Interface Drops",
        units: "drops/s",
        device_option: "drops",
        dims: &[
            dim("inbound").incremental(|s| s.drops.received.into()),
            dim("outbound")
                .scale(-1, 1)
                .incremental(|s| s.drops.sent.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_fifo",
        id: "{}",
        context: "net.fifo",
        family: "{}",
        priority: 7004,
        title: "Interface FIFO Buffer Errors",
        units: "errors",
        device_option: "fifo",
        dims: &[
            dim("receive").incremental(|s| s.fifo.received.into()),
            dim("transmit")
                .scale(-1, 1)
                .incremental(|s| s.fifo.sent.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_compressed",
        id: "{}",
        context: "net.compressed",
        family: "{}",
        priority: 7005,
        title: "Compressed Packets",
        units: "packets/s",
        // only CSLIP and PPP have them
        switch: Switch::OnDemand("compressed packets for all interfaces", Toggle::No),
        device_option: "compressed",
        dims: &[
            dim("received").incremental(|s| s.compressed.received.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|s| s.compressed.sent.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_events",
        id: "{}",
        context: "net.events",
        family: "{}",
        priority: 7006,
        title: "Network Interface Events",
        units: "events/s",
        device_option: "events",
        dims: &[
            dim("frames").incremental(|s| s.frames.into()),
            dim("collisions")
                .scale(-1, 1)
                .incremental(|s| s.collisions.into()),
            dim("carrier")
                .scale(-1, 1)
                .incremental(|s| s.carrier_losses.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_speed",
        id: "{}",
        context: "net.speed",
        family: "{}",
        priority: 7007,
        title: "Interface Speed",
        units: "kilobits/s",
        device_option: "speed",
        dims: &[dim("speed").absolute(|s| Value::or_absent(s.speed.map(kilobits)))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_duplex",
        id: "{}",
        context: "net.duplex",
        family: "{}",
        priority: 7008,
        title: "Interface Duplex State",
        units: "state",
        device_option: "duplex",
        dims: &[
            dim("full").absolute(|s| duplex(s, |d| d == b'f')),
            dim("half").absolute(|s| duplex(s, |d| d == b'h')),
            dim("unknown").absolute(|s| duplex(s, |d| d != b'f' && d != b'h')),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_operstate",
        id: "{}",
        context: "net.operstate",
        family: "{}",
        priority: 7009,
        title: "Interface Operational State",
        units: "state",
        device_option: "operstate",
        dims: &[
            dim("up").absolute(|s| is(s, Operstate::Up)),
            dim("down").absolute(|s| is(s, Operstate::Down)),
            dim("notpresent").absolute(|s| is(s, Operstate::NotPresent)),
            dim("lowerlayerdown").absolute(|s| is(s, Operstate::LowerLayerDown)),
            dim("testing").absolute(|s| is(s, Operstate::Testing)),
            dim("dormant").absolute(|s| is(s, Operstate::Dormant)),
            dim("unknown").absolute(|s| is(s, Operstate::Unknown)),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_carrier",
        id: "{}",
        context: "net.carrier",
        family: "{}",
        priority: 7010,
        title: "Interface Physical Link State",
        units: "state",
        device_option: "carrier",
        dims: &[
            dim("up").absolute(|s| Value::or_absent(s.carrier)),
            dim("down").absolute(|s| Value::or_absent(s.carrier.map(|up| !up))),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "net_mtu",
        id: "{}",
        context: "net.mtu",
        family: "{}",
        priority: 7011,
        title: "Interface MTU",
        units: "octets",
        device_option: "mtu",
        dims: &[dim("mtu").absolute(|s| Value::or_absent(s.mtu))],
        ..ChartDef::LINE
    },
];

/// The ids and contexts of the same charts for a container.
const IN_CONTAINER: [(&str, &str); 12] = [
    ("net_{}", "{}cgroup.net_net"),
    ("net_packets_{}", "{}cgroup.net_packets"),
    ("net_errors_{}", "{}cgroup.net_errors"),
    ("net_drops_{}", "{}cgroup.net_drops"),
    ("net_fifo_{}", "{}cgroup.net_fifo"),
    ("net_compressed_{}", "{}cgroup.net_compressed"),
    ("net_events_{}", "{}cgroup.net_events"),
    ("net_speed_{}", "{}cgroup.net_speed"),
    ("net_duplex_{}", "{}cgroup.net_duplex"),
    ("net_operstate_{}", "{}cgroup.net_operstate"),
    ("net_carrier_{}", "{}cgroup.net_carrier"),
    ("net_mtu_{}", "{}cgroup.net_mtu"),
];

const fn in_container(mut charts: [ChartDef<Sample>; 12]) -> [ChartDef<Sample>; 12] {
    let mut at = 0;
    while at < charts.len() {
        charts[at].type_id = "{}";
        charts[at].id = IN_CONTAINER[at].0;
        charts[at].context = IN_CONTAINER[at].1;
        charts[at].family = "net";
        charts[at].priority += 43000 - 7000;
        at += 1;
    }
    charts
}

static HOST_CHARTS: [ChartDef<Sample>; 12] = HOST;
static CONTAINER_CHARTS: [ChartDef<Sample>; 12] = in_container(HOST);
/// The context of the chart whose values cgroups reads.
const CONTAINER_BANDWIDTH: &str = "{}cgroup.net_net";

static SYSTEM_CHART: [ChartDef<Pair>; 1] = [ChartDef {
    type_id: "system",
    id: "net",
    family: "network",
    title: "Physical Network Interfaces Aggregated Bandwidth",
    units: "kilobits/s",
    priority: 500,
    dims: &[
        dim("InOctets")
            .named("received")
            .scale(8, 1000)
            .incremental(|p| p.received.into()),
        dim("OutOctets")
            .named("sent")
            .scale(-8, 1000)
            .incremental(|p| p.sent.into()),
    ],
    ..ChartDef::AREA
}];

struct Interface {
    enabled: bool,
    /// The label `interface_type`.
    kind: &'static str,
    is_virtual: bool,
    /// There are no charts until then.
    wait_until: Duration,
    charts: Charts<Sample>,
    container_table: Table<Sample>,
    speed: Option<Attribute>,
    duplex: Option<Attribute>,
    operstate: Option<Attribute>,
    carrier: Option<Attribute>,
    mtu: Option<Attribute>,
    container: Option<InContainer>,
}

struct InContainer {
    interface: Arc<ContainerInterface>,
    received: Reading,
    sent: Reading,
}

impl Device for Interface {
    fn gone(&mut self) {
        self.charts.obsolete();
        if let Some(container) = &self.container {
            container.interface.set_traffic(f64::NAN, f64::NAN);
        }
    }
}

impl Interface {
    fn new(env: &NetDev, name: &str, now: Duration) -> Self {
        let options = env.env.options().device(name).only_if_set();
        let is_on = |option| options.toggle(option, Toggle::Yes) != Toggle::No;
        let sys = |file: &str, wanted: bool| {
            let path = env.env.host_path(&format!("/sys/class/net/{name}/{file}"));
            wanted.then(|| Attribute::new(path))
        };
        // in LXC the interface of the container is virtual, but for its users it is the real one
        let found_virtual = env
            .env
            .host_path(&format!("/sys/devices/virtual/net/{name}"))
            .exists()
            && !(env.env.setup.in_lxc && name.starts_with("eth"));
        // the option decides on the wait and on the total, not on what the interface is
        let is_virtual = options.boolean("virtual", found_virtual);
        let enabled = Toggle::from(!env.disabled.matches(name));
        let kind = if found_virtual { "virtual" } else { "real" };
        let instance = Instance::new(name)
            .label("interface_type", kind)
            .label("device", name);
        Self {
            enabled: options.toggle("enabled", enabled) != Toggle::No,
            kind,
            is_virtual,
            wait_until: if is_virtual && !env.never_moved.matches(name) {
                now + env.delay
            } else {
                now
            },
            charts: env.host.for_device(&options).charts(instance),
            container_table: env.container.for_device(&options),
            // the speed is also a variable of the chart of the bandwidth, which must be there
            speed: sys("speed", !found_virtual && is_on("bandwidth")),
            duplex: sys("duplex", !found_virtual && is_on("duplex")),
            operstate: sys("operstate", is_on("operstate")),
            carrier: sys(
                "carrier",
                is_on("carrier") || is_on("duplex") || is_on("speed"),
            ),
            mtu: sys("mtu", is_on("mtu")),
            container: None,
        }
    }

    fn move_to(&mut self, container: Arc<ContainerInterface>, host_labels: [(&str, &str); 2]) {
        let mut instance = Instance::new(&*container.device)
            .type_id(&*container.type_id)
            .context(&*container.context);
        for (name, value) in host_labels {
            instance = instance.label(name, value);
        }
        self.charts.obsolete();
        self.charts = self.container_table.charts(
            instance
                .labels(container.labels.iter().cloned())
                .label("container_device", &*container.device),
        );
        self.wait_until = Duration::ZERO;
        self.container = Some(InContainer {
            interface: container,
            received: Reading::NONE,
            sent: Reading::NONE,
        });
    }

    /// Adds what is not in `/proc/net/dev`.
    fn attributes(&mut self, sample: &mut Sample, now: Duration) {
        let number = |of: &mut Option<Attribute>| of.as_mut()?.number(now);
        let carrier = number(&mut self.carrier).map(|up| up == 1);
        sample.carrier = carrier;
        // an interface that is down has a speed of zero, and so has one that does not tell
        sample.speed = self
            .speed
            .as_mut()
            .map(|speed| carrier.and_then(|_| speed.number(now)).unwrap_or(0));
        sample.duplex = self.duplex.as_mut().map(|duplex| {
            let first = |text: &str| text.bytes().next().unwrap_or_default();
            carrier
                .and_then(|_| duplex.read(now, first))
                .unwrap_or_default()
        });
        let operstate = self.operstate.as_mut();
        sample.operstate = operstate.and_then(|file| file.read(now, Operstate::new));
        sample.mtu = number(&mut self.mtu);
    }

    fn update(&mut self, cx: &Cx<'_>, sample: &Sample) {
        let Some(container) = &mut self.container else {
            self.charts.update(cx, sample);
            return;
        };
        self.charts.update(cx, &sample.seen_from_inside());
        if container.received.is_none() {
            container.received = self.charts.reading(CONTAINER_BANDWIDTH, "received");
            container.sent = self.charts.reading(CONTAINER_BANDWIDTH, "sent");
        }
        let (received, sent) = (container.received.get(), container.sent.get());
        container.interface.set_traffic(received, -sent);
    }
}

struct NetDev {
    env: Env,
    disabled: SimplePattern,
    /// Virtual interfaces that never belong to a container, so there is nothing to wait for.
    never_moved: SimplePattern,
    delay: Duration,
    host: Table<Sample>,
    container: Table<Sample>,
}

struct Collector {
    file: KeptFile,
    net_dev: NetDev,
    interfaces: Devices<String, Interface>,
    system: Charts<Pair>,
}

fn pattern(list: &str) -> SimplePattern {
    SimplePattern::new(list, PatternSeparators::Whitespace, PrefixMode::Exact, true)
}

impl Collector {
    fn new(env: &Env, delay: Duration) -> Result<Self, Failure> {
        // with a prefix, `self` is not in the network of the host
        let path = if env.setup.host_prefix.as_os_str().is_empty() {
            "/proc/net/dev"
        } else {
            "/proc/1/net/dev"
        };
        let host = env.table(&HOST_CHARTS);
        let disabled = env.options().text(
            "disable by default interfaces matching",
            "lo fireqos* *-ifb fwpr* fwbr* fwln* ifb4*",
        );
        Ok(Self {
            net_dev: NetDev {
                env: env.clone(),
                disabled: pattern(&disabled),
                never_moved: pattern("bond* vlan* vmbr* wg* vpn* tun* gre* docker*"),
                delay,
                host,
                container: env.table(&CONTAINER_CHARTS),
            },
            interfaces: Devices::default(),
            system: env.table(&SYSTEM_CHART).charts(Instance::default()),
            file: KeptFile::open(env.host_path(path))?,
        })
    }
}

impl Module for Collector {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(",|");
        let Self {
            file,
            net_dev,
            interfaces,
            system,
        } = self;
        let now = cx.tick.uptime;
        let assigned = &net_dev.env.setup.shared.interfaces;
        let mut total = Pair::default();
        interfaces.scan(|interfaces| {
            for line in file.read()?.lines().skip(2) {
                // the counters may follow the colon without a space
                let Some((name, counters)) = line.split_once(':') else {
                    continue;
                };
                let name = name.trim();
                let Some(counters) = WORDS.first::<16>(counters) else {
                    continue;
                };
                let interface = interfaces.visit(name, || Interface::new(net_dev, name, now));
                if !interface.enabled {
                    continue;
                }
                if let Some(container) = assigned.container_of(name)
                    && !interface
                        .container
                        .as_ref()
                        .is_some_and(|known| Arc::ptr_eq(&known.interface, &container))
                {
                    let labels = [("interface_type", interface.kind), ("device", name)];
                    interface.move_to(container, labels);
                }
                if now < interface.wait_until {
                    continue;
                }
                let mut sample = parse(counters);
                if !interface.is_virtual {
                    total.received = total.received.wrapping_add(sample.bytes.received);
                    total.sent = total.sent.wrapping_add(sample.bytes.sent);
                }
                interface.attributes(&mut sample, now);
                interface.update(cx, &sample);
            }
            Ok::<_, Failure>(())
        })?;
        system.update(cx, &total);
        Ok(())
    }
}

fn parse(counters: [&str; 16]) -> Sample {
    let [
        rbytes,
        rpackets,
        rerrors,
        rdrops,
        rfifo,
        frames,
        rcompressed,
        multicast,
        tbytes,
        tpackets,
        terrors,
        tdrops,
        tfifo,
        collisions,
        carrier,
        tcompressed,
    ] = counters;
    Sample {
        bytes: Pair::new(rbytes, tbytes),
        packets: Pair::new(rpackets, tpackets),
        errors: Pair::new(rerrors, terrors),
        drops: Pair::new(rdrops, tdrops),
        fifo: Pair::new(rfifo, tfifo),
        compressed: Pair::new(rcompressed, tcompressed),
        multicast: number(multicast),
        frames: number(frames),
        collisions: number(collisions),
        carrier_losses: number(carrier),
        ..Sample::default()
    }
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let is_set = |name| std::env::var_os(name).is_some();
    let in_kubernetes = is_set("KUBERNETES_SERVICE_HOST") && is_set("KUBERNETES_SERVICE_PORT");
    // the time that cgroups needs to find the container of a new interface
    let delay = Duration::from_secs(if in_kubernetes { 300 } else { 40 });
    Ok(Box::new(Collector::new(env, delay)?))
}
