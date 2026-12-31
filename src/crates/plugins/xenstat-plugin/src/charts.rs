// SPDX-License-Identifier: GPL-3.0-or-later
//! From snapshots to charts: those of the host, and for each domain its own, with one set for each of its disks and
//! network interfaces.

use std::collections::HashSet;
use std::convert::Infallible;

use nd_plugin::{
    Algorithm, ChartDef, Charts, Cx, Device, Devices, DimensionSpec, DynChart, DynDim, DynTable,
    Env, Failure, Instance, Module, Table, Value, dim,
};
use nd_text::sanitize;

use crate::snapshot::{DiskCounters, Domain, Host, Nic, Source};

const MIB: i32 = 1024 * 1024;
const NS_PER_SECOND: i32 = 1_000_000_000;

/// The names of charts have the UUID without its last digit, as they always had; more would rename them all.
const UUID_IN_NAMES: usize = 35;
/// The names are cut here as they always were.
const TYPE_ID_MAX: usize = 199;

struct HostSample {
    host: Host,
    domains: usize,
}

static HOST: [ChartDef<HostSample>; 4] = [
    ChartDef {
        type_id: "xenstat",
        id: "mem",
        family: "memory",
        title: "Memory Usage",
        units: "MiB",
        priority: 30003,
        dims: &[
            dim("free")
                .scale(1, MIB)
                .absolute(|s: &HostSample| s.host.free_memory.into()),
            dim("used").scale(1, MIB).absolute(|s: &HostSample| {
                s.host
                    .total_memory
                    .saturating_sub(s.host.free_memory)
                    .into()
            }),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "xenstat",
        id: "domains",
        family: "domains",
        title: "Number of Domains",
        units: "domains",
        priority: 30005,
        dims: &[dim("domains").absolute(|s: &HostSample| (s.domains as u64).into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "xenstat",
        id: "cpus",
        family: "cpu",
        title: "Number of CPUs",
        units: "cpus",
        priority: 30001,
        dims: &[dim("cpus").absolute(|s: &HostSample| s.host.cpus.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "xenstat",
        id: "cpu_freq",
        family: "cpu",
        title: "CPU Frequency",
        units: "MHz",
        priority: 30002,
        dims: &[dim("frequency")
            .scale(1, 1_000_000)
            .absolute(|s: &HostSample| s.host.cpu_hz.into())],
        ..ChartDef::LINE
    },
];

static DOMAIN: [ChartDef<Domain>; 3] = [
    ChartDef {
        type_id: "{}",
        id: "states",
        context: "xendomain.states",
        family: "states",
        title: "Domain States",
        units: "boolean",
        priority: 30101,
        dims: &[
            dim("running").absolute(|d: &Domain| d.states.running.into()),
            dim("blocked").absolute(|d: &Domain| d.states.blocked.into()),
            dim("paused").absolute(|d: &Domain| d.states.paused.into()),
            dim("shutdown").absolute(|d: &Domain| d.states.shutdown.into()),
            dim("crashed").absolute(|d: &Domain| d.states.crashed.into()),
            dim("dying").absolute(|d: &Domain| d.states.dying.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "cpu",
        context: "xendomain.cpu",
        family: "cpu",
        title: "CPU Usage (100% = 1 core)",
        units: "percentage",
        priority: 30102,
        dims: &[dim("used")
            .scale(100, NS_PER_SECOND)
            .incremental(|d: &Domain| d.cpu_ns.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "mem",
        context: "xendomain.mem",
        family: "memory",
        title: "Memory Reservation",
        units: "MiB",
        priority: 30104,
        dims: &[
            dim("maximum")
                .scale(1, MIB)
                .absolute(|d: &Domain| Value::or_absent(d.memory.maximum)),
            dim("current")
                .scale(1, MIB)
                .absolute(|d: &Domain| d.memory.current.into()),
        ],
        ..ChartDef::LINE
    },
];

/// Its dimensions are the virtual processors that are online.
static VCPUS: ChartDef<()> = ChartDef {
    type_id: "{}",
    id: "vcpu",
    context: "xendomain.vcpu",
    family: "cpu",
    title: "CPU Usage per VCPU",
    units: "percentage",
    priority: 30103,
    ..ChartDef::LINE
};

static DISK: [ChartDef<DiskCounters>; 3] = [
    ChartDef {
        type_id: "{}",
        id: "oo_req_vbd{}",
        context: "xendomain.oo_req_vbd",
        family: "vbd",
        title: "VBD{} \"Out Of\" Requests",
        units: "requests/s",
        priority: 30200,
        dims: &[dim("requests").incremental(|d: &DiskCounters| d.out_of_requests.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "requests_vbd{}",
        context: "xendomain.requests_vbd",
        family: "vbd",
        title: "VBD{} Requests",
        units: "requests/s",
        priority: 30300,
        dims: &[
            dim("read").incremental(|d: &DiskCounters| d.read_requests.into()),
            dim("write")
                .scale(-1, 1)
                .incremental(|d: &DiskCounters| d.write_requests.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "sectors_vbd{}",
        context: "xendomain.sectors_vbd",
        family: "vbd",
        title: "VBD{} Read/Written Sectors",
        units: "sectors/s",
        priority: 30400,
        dims: &[
            dim("read").incremental(|d: &DiskCounters| d.read_sectors.into()),
            dim("write")
                .scale(-1, 1)
                .incremental(|d: &DiskCounters| d.write_sectors.into()),
        ],
        ..ChartDef::LINE
    },
];

// The errors and drops charts share the priority of the packets charts.
static NIC: [ChartDef<Nic>; 4] = [
    ChartDef {
        type_id: "{}",
        id: "bytes_network{}",
        context: "xendomain.bytes_network",
        family: "network",
        title: "Network{} Received/Sent Bytes",
        units: "kilobits/s",
        priority: 30500,
        dims: &[
            dim("received")
                .scale(8, 1000)
                .incremental(|n: &Nic| n.received.bytes.into()),
            dim("sent")
                .scale(-8, 1000)
                .incremental(|n: &Nic| n.sent.bytes.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "packets_network{}",
        context: "xendomain.packets_network",
        family: "network",
        title: "Network{} Received/Sent Packets",
        units: "packets/s",
        priority: 30600,
        dims: &[
            dim("received").incremental(|n: &Nic| n.received.packets.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n: &Nic| n.sent.packets.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "errors_network{}",
        context: "xendomain.errors_network",
        family: "network",
        title: "Network{} Receive/Transmit Errors",
        units: "errors/s",
        priority: 30600,
        dims: &[
            dim("received").incremental(|n: &Nic| n.received.errors.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n: &Nic| n.sent.errors.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "{}",
        id: "drops_network{}",
        context: "xendomain.drops_network",
        family: "network",
        title: "Network{} Receive/Transmit Drops",
        units: "drops/s",
        priority: 30600,
        dims: &[
            dim("received").incremental(|n: &Nic| n.received.drops.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n: &Nic| n.sent.drops.into()),
        ],
        ..ChartDef::LINE
    },
];

/// What the ids of all charts of a domain begin with.
fn type_id(name: &[u8], uuid: &str) -> String {
    let name = sanitize::fix_chart_name(name);
    let uuid = uuid.get(..UUID_IN_NAMES).unwrap_or(uuid);
    let mut id = format!("xendomain_{}_{uuid}", String::from_utf8_lossy(&name));
    let mut length = id.len().min(TYPE_ID_MAX);
    while !id.is_char_boundary(length) {
        length -= 1;
    }
    id.truncate(length);
    id
}

/// The charts of the disk or interface at a position among those of its domain.
fn numbered<S>(table: &Table<S>, type_id: &str, position: usize) -> Charts<S> {
    let number = position.to_string();
    let priority = i32::try_from(position).unwrap_or(0);
    table.charts(
        Instance::new(number.as_str())
            .type_id(type_id)
            .title(number.as_str())
            .priority(priority),
    )
}

/// The charts at a position, and the device or interface that has it now.
struct Numbered<S: 'static> {
    device: u32,
    charts: Charts<S>,
}

impl<S> Numbered<S> {
    fn show(&mut self, cx: &Cx<'_>, device: u32, sample: &S) {
        // The counters of another one have nothing to do with those before: no rate between them.
        if std::mem::replace(&mut self.device, device) != device {
            self.charts.restart_rates();
        }
        self.charts.update(cx, sample);
    }
}

impl<S> Device for Numbered<S> {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

struct DomainCharts {
    type_id: String,
    domain: Charts<Domain>,
    vcpus: DynChart,
    /// By position, since that is what their names have.
    disks: Devices<usize, Numbered<DiskCounters>>,
    nics: Devices<usize, Numbered<Nic>>,
}

impl Device for DomainCharts {
    fn gone(&mut self) {
        tracing::debug!("the domain of {} is gone", self.type_id);
        self.domain.obsolete();
        self.vcpus.obsolete();
        self.disks.values_mut().for_each(Device::gone);
        self.nics.values_mut().for_each(Device::gone);
    }
}

struct Tables {
    domain: Table<Domain>,
    vcpus: DynTable,
    disk: Table<DiskCounters>,
    nic: Table<Nic>,
}

impl DomainCharts {
    fn new(tables: &Tables, type_id: &str) -> Self {
        let instance = || Instance::new(type_id);
        Self {
            type_id: type_id.to_owned(),
            domain: tables.domain.charts(instance()),
            vcpus: tables.vcpus.chart(instance()),
            disks: Devices::default(),
            nics: Devices::default(),
        }
    }

    fn update(&mut self, cx: &Cx<'_>, tables: &Tables, domain: &Domain) {
        self.domain.update(cx, domain);

        let online: Vec<(String, u64)> = domain
            .vcpus
            .iter()
            .enumerate()
            .filter(|(_, vcpu)| vcpu.online)
            .map(|(number, vcpu)| (format!("vcpu{number}"), vcpu.ns))
            .collect();
        self.vcpus.update(
            cx,
            online.iter().map(|(id, ns)| DynDim {
                spec: DimensionSpec {
                    id,
                    name: "",
                    algorithm: Algorithm::Incremental,
                    multiplier: 100,
                    divisor: NS_PER_SECOND,
                    hidden: false,
                },
                value: (*ns).into(),
            }),
        );

        let type_id = &self.type_id;

        let mut disks = domain.disks.clone();
        disks.sort_by_key(|disk| disk.device);
        let Ok(()) = self.disks.scan(|scan| {
            for (position, disk) in disks.iter().enumerate() {
                // A disk without statistics keeps its position, and has no charts meanwhile.
                if let Some(counters) = &disk.counters {
                    let new = || Numbered {
                        device: disk.device,
                        charts: numbered(&tables.disk, type_id, position),
                    };
                    scan.visit(&position, new).show(cx, disk.device, counters);
                }
            }
            Ok::<(), Infallible>(())
        });

        let mut nics = domain.nics.clone();
        nics.sort_by_key(|nic| nic.number);
        let Ok(()) = self.nics.scan(|scan| {
            for (position, nic) in nics.iter().enumerate() {
                let new = || Numbered {
                    device: nic.number,
                    charts: numbered(&tables.nic, type_id, position),
                };
                scan.visit(&position, new).show(cx, nic.number, nic);
            }
            Ok::<(), Infallible>(())
        });
    }
}

/// The module of the plugin: asks its source at each tick.
pub struct Collector<S> {
    source: S,
    host: Charts<HostSample>,
    tables: Tables,
    /// By what their ids begin with, so that a domain that is renamed gets new charts.
    domains: Devices<String, DomainCharts>,
}

impl<S: Source> Collector<S> {
    pub fn new<X>(env: &Env<X>, source: S) -> Self {
        Self {
            source,
            host: env.table(&HOST).charts(Instance::default()),
            tables: Tables {
                domain: env.table(&DOMAIN),
                vcpus: env.dynamic(&VCPUS),
                disk: env.table(&DISK),
                nic: env.table(&NIC),
            },
            domains: Devices::default(),
        }
    }
}

impl<S: Source> Module for Collector<S> {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let Some(snapshot) = self.source.snapshot() else {
            return Err(Failure::Skip(
                "libxenstat cannot read the statistics".to_owned(),
            ));
        };
        // Above 256 domains libxenstat lists some twice; only the first of them has the disks and interfaces.
        let mut seen = HashSet::new();
        let domains: Vec<&Domain> = snapshot
            .domains
            .iter()
            .filter(|domain| seen.insert(domain.id))
            .collect();
        self.host.update(
            cx,
            &HostSample {
                host: snapshot.host,
                domains: domains.len(),
            },
        );

        let tables = &self.tables;
        let Ok(()) = self.domains.scan(|scan| {
            for domain in domains {
                let Some(uuid) = &domain.uuid else { continue };
                let type_id = type_id(&domain.name, uuid);
                let new = || {
                    tracing::debug!(
                        "domain {} is new, its charts begin with {type_id}",
                        domain.id
                    );
                    DomainCharts::new(tables, &type_id)
                };
                scan.visit(&type_id, new).update(cx, tables, domain);
            }
            Ok::<(), Infallible>(())
        });
        Ok(())
    }
}

#[cfg(test)]
#[path = "charts_tests.rs"]
mod tests;
