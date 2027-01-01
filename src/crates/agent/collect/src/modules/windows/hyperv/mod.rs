// SPDX-License-Identifier: GPL-3.0-or-later
//! The virtual machines of a Hyper-V host, their disks and network adapters, the virtual switches, and the partition of
//! the host itself.

mod tables;
#[cfg(test)]
mod tests;

use indexmap::IndexMap;
use nd_collect_framework::perf::{Object, Query, Reader, Row, Snapshot};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Device, Failure, Instance, Module, Table, Value};

pub(super) const MODULE: ModuleDef = windows_module::<HyperV>("PerflibHyperV");

/// For so many collections the charts of an instance that is gone are kept, as it may come back.
const KEPT_FOR: u8 = 12;

/// An object with one instance for each thing that has charts.
struct Kind {
    object: Object,
    charts: &'static [ChartDef<Row>],
    /// The label with the name of the instance; none for the partition of the host.
    label: Option<&'static str>,
    /// Whether `_Total` has charts of its own.
    has_total: bool,
}

static KINDS: [Kind; 6] = [
    Kind {
        object: Object {
            name: "Hyper-V Dynamic Memory VM",
            counters: &[
                "Physical Memory",
                "Guest Visible Physical Memory",
                "Guest Available Memory",
                "Current Pressure",
                "Maximum Pressure",
                "Minimum Pressure",
                "Memory Add Operations",
                "Memory Remove Operations",
                "Added Memory",
                "Removed Memory",
            ],
        },
        charts: &tables::MEMORY,
        label: Some("vm_name"),
        has_total: true,
    },
    Kind {
        object: Object {
            name: "Hyper-V VM Vid Partition",
            counters: &[
                "Physical Pages Allocated",
                "Remote Physical Pages",
                "Preferred NUMA Node Index",
            ],
        },
        charts: &tables::VID_PARTITION,
        label: Some("vm_name"),
        has_total: false,
    },
    Kind {
        object: Object {
            name: "Hyper-V Hypervisor Root Partition",
            counters: &[
                "4K device pages",
                "2M device pages",
                "1G device pages",
                "4K GPA pages",
                "2M GPA pages",
                "1G GPA pages",
                "GPA Space Modifications/sec",
                "Attached Devices",
                "Deposited Pages",
                "Device DMA Errors",
                "Device Interrupt Errors",
                "Device Interrupt Mappings",
                "Device Interrupt Throttle Events",
                "GPA Pages",
                "I/O TLB Flush Cost",
                "I/O TLB Flushes/sec",
                "Address Spaces",
                "Recommended Virtual TLB Size",
                "Skipped Timer Ticks",
                "Virtual TLB Pages",
                // as Windows spells it
                "Virtual TLB Flush Entires/sec",
            ],
        },
        charts: &tables::ROOT_PARTITION,
        label: None,
        has_total: false,
    },
    Kind {
        object: Object {
            name: "Hyper-V Virtual Storage Device",
            counters: &[
                "Read Count",
                "Write Count",
                "Read Bytes/sec",
                "Write Bytes/sec",
                "Error Count",
                "Queue Length",
                "Lower Queue Length",
                "Latency",
                "Lower Latency",
                "Throughput",
                "Normalized Throughput",
                "Io Quota Replenishment Rate",
            ],
        },
        charts: &tables::STORAGE_DEVICE,
        label: Some("vm_storage_device"),
        has_total: false,
    },
    Kind {
        object: Object {
            name: "Hyper-V Virtual Switch",
            counters: &[
                "Bytes/sec",
                "Bytes Received/sec",
                "Bytes Sent/sec",
                "Packets/sec",
                "Packets Received/sec",
                "Packets Sent/sec",
                "Directed Packets Received/sec",
                "Directed Packets Sent/sec",
                "Broadcast Packets Received/sec",
                "Broadcast Packets Sent/sec",
                "Multicast Packets Received/sec",
                "Multicast Packets Sent/sec",
                "Dropped Packets Incoming/sec",
                "Dropped Packets Outgoing/sec",
                "Extensions Dropped Packets Incoming/sec",
                "Extensions Dropped Packets Outgoing/sec",
                "Packets Flooded",
                "Learned Mac Addresses",
                "Purged Mac Addresses",
                "Number of Send Channel Moves/sec",
                "Number of VMQ Moves/sec",
            ],
        },
        charts: &tables::SWITCH,
        label: Some("vswitch"),
        has_total: false,
    },
    Kind {
        object: Object {
            name: "Hyper-V Virtual Network Adapter",
            counters: &[
                "Dropped Packets Incoming/sec",
                "Dropped Packets Outgoing/sec",
                "Packets Received/sec",
                "Packets Sent/sec",
                "Bytes Received/sec",
                "Bytes Sent/sec",
                "IPsec offload Bytes Receive/sec",
                "IPsec offload Bytes Sent/sec",
                "Directed Packets Received/sec",
                "Directed Packets Sent/sec",
                "Broadcast Packets Received/sec",
                "Broadcast Packets Sent/sec",
                "Multicast Packets Received/sec",
                "Multicast Packets Sent/sec",
            ],
        },
        charts: &tables::NETWORK_ADAPTER,
        label: Some("vm_net_interface"),
        has_total: false,
    },
];

static HEALTH: Object = Object {
    name: "Hyper-V Virtual Machine Health Summary",
    counters: &["Health Ok", "Health Critical"],
};

/// One instance for each virtual processor, `<machine>:Hv VP <n>`; their times are added up for the machine.
static PROCESSORS: Object = Object {
    name: "Hyper-V Hypervisor Virtual Processor",
    counters: &[
        "% Total Run Time",
        "% Guest Run Time",
        "% Hypervisor Run Time",
        "% Remote Run Time",
    ],
};

/// The times of a virtual machine, in units of 100 ns.
struct Vm {
    total: Value,
    guest: Value,
    hypervisor: Value,
    remote: Value,
}

/// What the virtual processors of one machine gave in one collection.
#[derive(Default)]
struct Added {
    /// How much each of the counters grew.
    times: [u64; 4],
    /// A virtual processor lacks this counter, so the machine has no sum of it.
    lacks: [bool; 4],
    has_old_processor: bool,
    went_back: bool,
}

impl Added {
    fn processor(&mut self, row: &Row) {
        self.has_old_processor |= !row.is_new();
        for (at, counter) in PROCESSORS.counters.iter().enumerate() {
            let (Some(times), Some(lacks)) = (self.times.get_mut(at), self.lacks.get_mut(at))
            else {
                continue;
            };
            let Some(now) = row.sample(counter) else {
                *lacks = true;
                continue;
            };
            let Some(before) = row.before(counter) else {
                continue;
            };
            match now.increase(&before) {
                Some(increase) => *times = times.wrapping_add(increase),
                None => self.went_back = true,
            }
        }
    }
}

/// The charts of the processors of one virtual machine. The sums are of increases only, so a processor that is added or
/// removed is no jump.
struct VmProcessors {
    charts: Charts<Vm>,
    sums: [u64; 4],
}

impl Device for VmProcessors {
    fn gone(&mut self) {
        self.charts.obsolete();
    }
}

impl VmProcessors {
    fn update(&mut self, cx: &Cx<'_>, added: &Added) {
        // a machine that started again has no rate for this collection
        if !added.has_old_processor || added.went_back {
            self.charts.restart_rates();
        }
        for (sum, time) in self.sums.iter_mut().zip(added.times) {
            *sum = sum.wrapping_add(time);
        }
        let [total, guest, hypervisor, remote] =
            std::array::from_fn(|at| match (added.lacks.get(at), self.sums.get(at)) {
                (Some(false), Some(sum)) => Value::from(*sum),
                _ => Value::Gap,
            });
        let vm = Vm {
            total,
            guest,
            hypervisor,
            remote,
        };
        self.charts.update(cx, &vm);
    }
}

/// Instances by name, which stay for [`KEPT_FOR`] collections after they are gone.
struct Kept<D>(IndexMap<String, (D, u8)>);

impl<D: Device> Kept<D> {
    fn visit(&mut self, name: &str, new: impl FnOnce() -> D) -> &mut D {
        let at = match self.0.get_index_of(name) {
            Some(at) => at,
            None => self.0.insert_full(name.to_owned(), (new(), 0)).0,
        };
        let (device, missed) = &mut self.0[at];
        *missed = 0;
        device
    }

    /// After each collection, with all that were there visited.
    fn expire(&mut self) {
        self.0.retain(|_, (device, missed)| {
            // 1 after the collection that saw it
            *missed += 1;
            let stays = *missed <= KEPT_FOR;
            if !stays {
                device.gone();
            }
            stays
        });
    }
}

struct Instances {
    kind: &'static Kind,
    reader: Reader,
    table: Table<Row>,
    kept: Kept<Charts<Row>>,
}

impl Instances {
    fn collect(&mut self, cx: &Cx<'_>, snapshot: &Snapshot<'_>) -> Result<(), Failure> {
        let Self {
            kind,
            reader,
            table,
            kept,
        } = self;
        // a machine without the object has none of its instances
        let rows = reader.read(snapshot)?.unwrap_or_default();
        let wanted = |row: &&Row| {
            !row.name().is_empty() && row.nth() == 0 && (kind.has_total || !row.is_total())
        };
        for row in rows.iter().filter(wanted) {
            let charts = kept.visit(row.name(), || {
                let instance = Instance::new(row.name()).sanitized();
                table.charts(match kind.label {
                    Some(label) => instance.label(label, row.name()),
                    None => instance,
                })
            });
            if row.is_new() {
                charts.restart_rates();
            }
            charts.update(cx, row);
        }
        kept.expire();
        Ok(())
    }
}

struct HyperV {
    query: Query,
    instances: Vec<Instances>,
    health: Reader,
    health_charts: Charts<Row>,
    processors: Reader,
    processor_table: Table<Vm>,
    vms: Kept<VmProcessors>,
}

impl Collector for HyperV {
    const EVERY: u32 = 5;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let mut objects: Vec<&Object> = KINDS.iter().map(|kind| &kind.object).collect();
        objects.extend([&HEALTH, &PROCESSORS]);
        let instances = KINDS.iter().map(|kind| Instances {
            kind,
            reader: Reader::new(&kind.object),
            table: env.table(kind.charts),
            kept: Kept(IndexMap::new()),
        });
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&objects),
            instances: instances.collect(),
            health: Reader::new(&HEALTH),
            health_charts: env.table(&tables::HEALTH).charts(Instance::default()),
            processors: Reader::new(&PROCESSORS),
            processor_table: env.table(&tables::PROCESSOR),
            vms: Kept(IndexMap::new()),
        }))
    }
}

impl HyperV {
    fn collect_processors(
        cx: &Cx<'_>,
        rows: &[Row],
        table: &Table<Vm>,
        vms: &mut Kept<VmProcessors>,
    ) {
        let mut added: IndexMap<&str, Added> = IndexMap::new();
        // a processor without a name belongs to some machine, and then no sum is known to be whole
        let mut has_nameless = false;
        for row in rows.iter().filter(|row| !row.is_total()) {
            let name = row.name();
            let vm = name.split_once(':').map_or(name, |(vm, _)| vm);
            if vm.is_empty() {
                has_nameless = true;
            } else {
                added.entry(vm).or_default().processor(row);
            }
        }
        for (vm, added) in added {
            let new = || VmProcessors {
                charts: table.charts(Instance::new(vm).sanitized().label("vm_name", vm)),
                sums: [0; 4],
            };
            let vm = vms.visit(vm, new);
            if !has_nameless {
                vm.update(cx, &added);
            }
        }
    }
}

impl Module for HyperV {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        for instances in &mut self.instances {
            instances.collect(cx, &snapshot)?;
        }
        // one row, and its chart gets a gap without it
        if let Some([health, ..]) = self.health.read(&snapshot)? {
            self.health_charts.update(cx, health);
        }
        let processors = self.processors.read(&snapshot)?.unwrap_or_default();
        Self::collect_processors(cx, processors, &self.processor_table, &mut self.vms);
        self.vms.expire();
        Ok(())
    }
}
