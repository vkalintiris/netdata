// SPDX-License-Identifier: GPL-3.0-or-later
//! `/sys/class/infiniband`: the ports of InfiniBand and Omni-Path adapters.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use nd_base::Algorithm;
use nd_text::pattern::{PrefixMode, Separators as PatternSeparators, SimplePattern};

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Device, Devices, Dim, DimensionSpec, DynChart, DynDim, DynTable, Env,
    Every, Factor, Failure, Instance, Module, ModuleDef, Section, Start, Switch, Table, Toggle,
    Value, Var, dim, number, read_once,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/sys/class/infiniband", "infiniband", Start::Module(start));

/// A file of a counter, the name of its dimension, and its direction.
type Counter = (&'static str, &'static str, i32);

const BYTES: [Counter; 2] = [
    ("port_rcv_data", "Received", 1),
    ("port_xmit_data", "Sent", -1),
];
const PACKETS: [Counter; 6] = [
    ("port_rcv_packets", "Received", 1),
    ("port_xmit_packets", "Sent", -1),
    ("multicast_rcv_packets", "Mcast rcvd", 1),
    ("multicast_xmit_packets", "Mcast sent", -1),
    ("unicast_rcv_packets", "Ucast rcvd", 1),
    ("unicast_xmit_packets", "Ucast sent", -1),
];
const ERRORS: [Counter; 13] = [
    ("port_rcv_errors", "Pkts malformated", 1),
    ("port_rcv_constraint_errors", "Pkts rcvd discarded ", 1),
    ("port_xmit_discards", "Pkts sent discarded", 1),
    ("port_xmit_wait", "Tick Wait to send", 1),
    ("VL15_dropped", "Pkts missed resource", 1),
    ("excessive_buffer_overrun_errors", "Buffer overrun", 1),
    ("link_downed", "Link Downed", 1),
    ("link_error_recovery", "Link recovered", 1),
    ("local_link_integrity_errors", "Link integrity err", 1),
    ("symbol_error", "Link minor errors", 1),
    ("port_rcv_remote_physical_errors", "Pkts rcvd with EBP", 1),
    (
        "port_rcv_switch_relay_errors",
        "Pkts rcvd discarded by switch",
        1,
    ),
    (
        "port_xmit_constraint_errors",
        "Pkts sent discarded by switch",
        1,
    ),
];
/// The hardware counters of Mellanox adapters, the only vendor whose counters are known.
const MLX_ERRORS: [Counter; 17] = [
    ("duplicate_request", "Duplicated packets", -1),
    ("implied_nak_seq_err", "Pkt Seq Num gap", 1),
    ("local_ack_timeout_err", "Ack timer expired", 1),
    ("out_of_buffer", "Drop missing buffer", 1),
    ("out_of_sequence", "Drop out of sequence", 1),
    ("packet_seq_err", "NAK sequence rcvd", 1),
    ("req_cqe_error", "CQE err Req", 1),
    ("resp_cqe_error", "CQE err Resp", 1),
    ("req_cqe_flush_error", "CQE Flushed err Req", 1),
    ("resp_cqe_flush_error", "CQE Flushed err Resp", 1),
    ("req_remote_access_errors", "Remote access err Req", 1),
    ("resp_remote_access_errors", "Remote access err Resp", 1),
    ("req_remote_invalid_request", "Remote invalid req", 1),
    ("resp_local_length_error", "Local length err Resp", 1),
    ("rnr_nak_retry_err", "RNR NAK Packets", 1),
    ("rp_cnp_ignored", "CNP Pkts ignored", 1),
    ("rx_icrc_encapsulated", "RoCE ICRC Errors", 1),
];
const MLX_PACKETS: [Counter; 12] = [
    ("np_cnp_sent", "RoCEv2 Congestion sent", 1),
    ("np_ecn_marked_roce_packets", "RoCEv2 Congestion rcvd", -1),
    ("rp_cnp_handled", "IB Congestion handled", 1),
    ("rx_atomic_requests", "ATOMIC req. rcvd", 1),
    ("rx_dct_connect", "Connection req. rcvd", 1),
    ("rx_read_requests", "Read req. rcvd", 1),
    ("rx_write_requests", "Write req. rcvd", 1),
    ("roce_adp_retrans", "RoCE retrans adaptive", 1),
    ("roce_adp_retrans_to", "RoCE retrans timeout", 1),
    ("roce_slow_restart", "RoCE slow restart", 1),
    ("roce_slow_restart_cnps", "RoCE slow restart congestion", 1),
    ("roce_slow_restart_trans", "RoCE slow restart count", 1),
];

const PRIORITY: i32 = 7100;

/// What the chart of the bandwidth shows.
#[derive(Default)]
struct Bandwidth {
    received: Option<u64>,
    sent: Option<u64>,
    /// Of the lanes.
    width: u64,
    /// Gigabits per second.
    speed: u64,
}

/// The counters count four bytes for each lane: these give kilobits.
fn lanes(s: &Bandwidth) -> i32 {
    i32::try_from(s.width.saturating_mul(8)).unwrap_or(i32::MAX)
}
fn lanes_back(s: &Bandwidth) -> i32 {
    -lanes(s)
}

static BANDWIDTH: [ChartDef<Bandwidth>; 1] = [ChartDef {
    type_id: "Infiniband",
    id: "ib_cntbytes_{}",
    context: "ib.bytes",
    family: "{}",
    title: "Bandwidth usage",
    units: "kilobits/s",
    priority: PRIORITY + 1,
    switch: Switch::OnDemand("bandwidth counters", Toggle::Yes),
    device_option: "bytes",
    dims: &[
        Dim {
            multiplier: Factor::Of(lanes),
            ..dim("Received")
                .scale(1, 1000)
                .incremental(|s: &Bandwidth| Value::or_gap(s.received))
        },
        Dim {
            multiplier: Factor::Of(lanes_back),
            ..dim("Sent")
                .scale(1, 1000)
                .incremental(|s: &Bandwidth| Value::or_gap(s.sent))
        },
    ],
    vars: &[Var {
        name: "link_speed",
        get: |s| Some(s.speed as f64),
    }],
    ..ChartDef::AREA
}];

const fn counted(
    id: &'static str,
    context: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    switch: Switch,
    device_option: &'static str,
) -> ChartDef<()> {
    ChartDef {
        type_id: "Infiniband",
        id,
        context,
        family: "{}",
        title,
        units,
        priority,
        switch,
        device_option,
        ..ChartDef::LINE
    }
}

static PACKET_CHART: ChartDef<()> = ChartDef {
    kind: ChartDef::<()>::AREA.kind,
    ..counted(
        "ib_cntpackets_{}",
        "ib.packets",
        "Packets Statistics",
        "packets/s",
        PRIORITY + 2,
        Switch::OnDemand("packets counters", Toggle::Yes),
        "packets",
    )
};
static ERROR_CHART: ChartDef<()> = counted(
    "ib_cnterrors_{}",
    "ib.errors",
    "Error Counters",
    "errors/s",
    PRIORITY + 3,
    Switch::OnDemand("errors counters", Toggle::Yes),
    "errors",
);
static HW_PACKET_CHART: ChartDef<()> = counted(
    "ib_hwcntpackets_{}",
    "ib.hwpackets",
    "Hardware Packets Statistics",
    "packets/s",
    PRIORITY + 5,
    Switch::OnDemand("hardware packets counters", Toggle::Auto),
    "hwpackets",
);
static HW_ERROR_CHART: ChartDef<()> = counted(
    "ib_hwcnterrors_{}",
    "ib.hwerrors",
    "Hardware Errors",
    "errors/s",
    PRIORITY + 4,
    Switch::OnDemand("hardware errors counters", Toggle::Auto),
    "hwerrors",
);

/// The number in a file; None when it cannot be read.
fn value(path: &Path) -> Option<u64> {
    read_once(path).ok().map(|text| number(text.trim()))
}

/// A chart of counters that are files of one directory.
struct Group {
    dir: PathBuf,
    counters: &'static [Counter],
    chart: DynChart,
}

impl Group {
    fn update(&mut self, cx: &Cx<'_>) {
        let dir = &self.dir;
        let dims = self.counters.iter().map(|(file, name, direction)| DynDim {
            spec: DimensionSpec {
                id: name,
                name: "",
                algorithm: Algorithm::Incremental,
                multiplier: *direction,
                divisor: 1,
                hidden: false,
            },
            value: Value::or_gap(value(&dir.join(file))),
        });
        self.chart.update(cx, dims);
    }
}

struct Port {
    enabled: bool,
    counters: PathBuf,
    sample: Bandwidth,
    bandwidth: Charts<Bandwidth>,
    /// Packets and errors, then those of the hardware, errors first.
    groups: Vec<Group>,
}

impl Device for Port {
    fn gone(&mut self) {
        self.bandwidth.obsolete();
        self.groups
            .iter_mut()
            .for_each(|group| group.chart.obsolete());
    }
}

impl Port {
    fn update(&mut self, cx: &Cx<'_>) {
        if !self.enabled {
            return;
        }
        let [received, sent] = BYTES.map(|(file, _, _)| self.counters.join(file));
        self.sample.received = value(&received);
        self.sample.sent = value(&sent);
        self.bandwidth.update(cx, &self.sample);
        self.groups.iter_mut().for_each(|group| group.update(cx));
    }
}

struct Tables {
    options: Section,
    bandwidth: Table<Bandwidth>,
    packets: DynTable,
    errors: DynTable,
    hw_errors: DynTable,
    hw_packets: DynTable,
}

impl Tables {
    /// Reads the options of the port, which is in `dir`.
    fn port(&self, dir: &Path, device: &str, name: &str) -> Port {
        let options = self.options.device(name);
        let instance = Instance::new(name);
        let counters = dir.join("counters");
        let bandwidth = self.bandwidth.for_device(&options);
        let group = |table: &DynTable, dir: &Path, counters: &'static [Counter]| Group {
            dir: dir.into(),
            counters,
            chart: table.chart(instance.clone()),
        };
        let packets = self.packets.for_device(&options);
        let errors = self.errors.for_device(&options);
        let mut groups = vec![
            group(&packets, &counters, &PACKETS),
            group(&errors, &counters, &ERRORS),
        ];
        let hardware = dir.join("hw_counters");
        if fs::read_dir(&hardware).is_ok() {
            let hw_packets = self.hw_packets.for_device(&options);
            let hw_errors = self.hw_errors.for_device(&options);
            if is_mellanox(dir, device) {
                groups.push(group(&hw_errors, &hardware, &MLX_ERRORS));
                groups.push(group(&hw_packets, &hardware, &MLX_PACKETS));
            }
        }
        Port {
            enabled: true,
            sample: Bandwidth::default(),
            bandwidth: bandwidth.charts(instance),
            counters,
            groups,
        }
    }
}

/// udev may rename `mlx5_0` to `ibp59s0` or `rocep59s0`, so the driver of the adapter counts too. `port` is
/// `DEVICE/ports/NUMBER`.
fn is_mellanox(port: &Path, device: &str) -> bool {
    let driver = port.parent().and_then(Path::parent);
    let driver = driver.and_then(|of| fs::read_link(of.join("device/driver")).ok());
    let name = driver.as_deref().and_then(Path::file_name);
    let is_mlx = |name: &str| name.starts_with("mlx");
    is_mlx(device) || name.and_then(|name| name.to_str()).is_some_and(is_mlx)
}

struct Infiniband {
    path: PathBuf,
    tables: Tables,
    only_active: bool,
    disabled: SimplePattern,
    refresh: Every,
    ports: Devices<String, Port>,
}

/// The names of the entries of a directory.
fn names(dir: &Path) -> io::Result<impl Iterator<Item = String>> {
    let entries = fs::read_dir(dir)?.flatten();
    Ok(entries.filter_map(|entry| entry.file_name().into_string().ok()))
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("dirname to monitor", "/sys/class/infiniband");
    let options = env.options();
    let tables = Tables {
        bandwidth: env.table(&BANDWIDTH),
        packets: env.dynamic(&PACKET_CHART),
        errors: env.dynamic(&ERROR_CHART),
        hw_packets: env.dynamic(&HW_PACKET_CHART),
        hw_errors: env.dynamic(&HW_ERROR_CHART),
        options: options.clone(),
    };
    let only_active = options.toggle("monitor only active ports", Toggle::Auto) != Toggle::No;
    let disabled = SimplePattern::new(
        options.text("disable by default interfaces matching", ""),
        PatternSeparators::Whitespace,
        PrefixMode::Exact,
        true,
    );
    let seconds = options.seconds("refresh ports state every", 30);
    fs::read_dir(&path).map_err(Failure::disable)?;
    Ok(Box::new(Infiniband {
        path,
        tables,
        only_active,
        disabled,
        refresh: Every::new(u32::try_from(seconds.max(0)).unwrap_or(u32::MAX)),
        ports: Devices::default(),
    }))
}

impl Infiniband {
    /// Looks for the ports, and at their state and speed.
    fn discover(&mut self) {
        let Self {
            path,
            tables,
            only_active,
            disabled,
            ports,
            ..
        } = self;
        let _: Result<(), ()> = ports.scan(|ports| {
            // a directory that cannot be read has no ports
            for device in names(path).into_iter().flatten() {
                let all = path.join(&device).join("ports");
                for number_of_port in names(&all).into_iter().flatten() {
                    let dir = all.join(&number_of_port);
                    // the standard counters are what makes it a port to monitor
                    if fs::read_dir(dir.join("counters")).is_err() {
                        continue;
                    }
                    let name = format!("{device}-{number_of_port}");
                    let port = ports.visit(name.as_str(), || tables.port(&dir, &device, &name));
                    if *only_active {
                        // "4: ACTIVE"
                        port.enabled = value(&dir.join("state")) == Some(4);
                    }
                    if port.enabled {
                        port.enabled = !disabled.matches(&name);
                    }
                    // "100 Gb/sec (4X EDR)"
                    port.sample.width = 4;
                    if let Ok(rate) = read_once(&dir.join("rate"))
                        && let Some((_, width)) = rate.split_once('(')
                    {
                        port.sample.speed = number(rate.trim());
                        port.sample.width = number(width);
                    }
                }
            }
            Ok(())
        });
    }
}

impl Module for Infiniband {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.refresh.due(&cx.tick) {
            self.discover();
        }
        self.ports.values_mut().for_each(|port| port.update(cx));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renamed_mellanox_port_is_known_by_its_driver() {
        let host = tempfile::tempdir().unwrap();
        let device = host.path().join("rocep59s0");
        let port = device.join("ports/1");
        fs::create_dir_all(&port).unwrap();
        fs::create_dir(device.join("device")).unwrap();
        assert!(!is_mellanox(&port, "rocep59s0"));
        assert!(is_mellanox(&port, "mlx5_0"));
        let driver = "../../../bus/pci/drivers/mlx5_core";
        std::os::unix::fs::symlink(driver, device.join("device/driver")).unwrap();
        assert!(is_mellanox(&port, "rocep59s0"));
    }
}
