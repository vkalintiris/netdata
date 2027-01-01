// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of Hyper-V: one table for each object of counters. In a dimension stands the counter that makes it.

use nd_collect_framework::perf::Row;

use super::Vm;
use crate::{ChartDef, Value, dim};

const MIB: i32 = 1024 * 1024;

/// A counter as it is.
macro_rules! raw {
    ($counter:literal) => {
        |row: &Row| row.raw($counter)
    };
}

/// A counter that means something only by its type, such as an average since the last sample: what Windows shows, that
/// many times larger.
macro_rules! shown {
    ($counter:literal, $scale:literal) => {
        |row: &Row| row.scaled($counter, $scale)
    };
}

/// Nanoseconds for each flush since the last sample: the type is that of a percentage, which makes 100 of each unit of
/// 100 ns. Without a flush it is no number, and Windows shows 0.
fn flush_cost(row: &Row) -> Value {
    let counter = "I/O TLB Flush Cost";
    match row.before(counter) {
        Some(_) => Value::scaled(row.value(counter).unwrap_or(0.0), 1.0),
        None => Value::Gap,
    }
}

/// A chart of one instance: its type is also its context.
macro_rules! chart {
    ($kind:ident $type_id:literal, $priority:literal, $units:literal, $title:literal, [$($dim:expr),+ $(,)?]) => {
        ChartDef {
            type_id: $type_id,
            id: "{}",
            context: concat!("hyperv.", $type_id),
            family: "hyperv",
            title: $title,
            units: $units,
            priority: $priority,
            dims: &[$($dim),+],
            ..ChartDef::$kind
        }
    };
}

pub(super) static MEMORY: [ChartDef<Row>; 6] = [
    chart!(LINE "vm_memory_physical", 20020, "bytes", "VM assigned memory", [
        dim("assigned").scale(MIB, 1).absolute(raw!("Physical Memory")),
    ]),
    chart!(LINE "vm_memory_physical_guest_visible", 20030, "bytes", "VM guest visible memory", [
        dim("visible").scale(MIB, 1).absolute(raw!("Guest Visible Physical Memory")),
        dim("available").scale(MIB, 1).absolute(raw!("Guest Available Memory")),
    ]),
    chart!(LINE "vm_memory_pressure_current", 20040, "percentage", "VM Memory Pressure", [
        dim("pressure").absolute(raw!("Current Pressure")),
    ]),
    chart!(LINE "vm_memory_pressure_limits", 20045, "percentage", "VM memory pressure limits", [
        dim("max").absolute(raw!("Maximum Pressure")),
        dim("min").absolute(raw!("Minimum Pressure")),
    ]),
    chart!(LINE "vm_memory_operations", 20046, "operations/s", "VM dynamic memory operations", [
        dim("add").incremental(raw!("Memory Add Operations")),
        dim("remove").scale(-1, 1).incremental(raw!("Memory Remove Operations")),
    ]),
    chart!(AREA "vm_memory_added_removed", 20047, "bytes/s", "VM dynamic memory adjustments", [
        dim("added").scale(MIB, 1).incremental(raw!("Added Memory")),
        dim("removed").scale(-MIB, 1).incremental(raw!("Removed Memory")),
    ]),
];

pub(super) static VID_PARTITION: [ChartDef<Row>; 3] = [
    chart!(LINE "vm_vid_physical_pages_allocated", 20050, "pages", "VM physical pages allocated", [
        dim("allocated").absolute(raw!("Physical Pages Allocated")),
    ]),
    chart!(LINE "vm_vid_remote_physical_pages", 20060, "pages", "VM physical pages not allocated from the preferred NUMA node", [
        dim("remote_physical").absolute(raw!("Remote Physical Pages")),
    ]),
    chart!(LINE "vm_vid_preferred_numa_node", 20065, "node", "VM preferred NUMA node index", [
        dim("index").absolute(raw!("Preferred NUMA Node Index")),
    ]),
];

pub(super) static HEALTH: [ChartDef<Row>; 1] = [ChartDef {
    type_id: "vms_health",
    id: "hyperv_health_status",
    context: "hyperv.vms_health",
    family: "hyperv",
    title: "Virtual machines health status",
    units: "vms",
    priority: 20170,
    dims: &[
        dim("ok").absolute(raw!("Health Ok")),
        dim("critical").absolute(raw!("Health Critical")),
    ],
    ..ChartDef::STACKED
}];

pub(super) static ROOT_PARTITION: [ChartDef<Row>; 17] = [
    chart!(LINE "root_partition_device_space_pages", 20700, "pages", "Root partition device space pages", [
        dim("4K").absolute(raw!("4K device pages")),
        dim("2M").absolute(raw!("2M device pages")),
        dim("1G").absolute(raw!("1G device pages")),
    ]),
    chart!(LINE "root_partition_gpa_space_pages", 20690, "pages", "Root partition GPA space pages", [
        dim("4K").absolute(raw!("4K GPA pages")),
        dim("2M").absolute(raw!("2M GPA pages")),
        dim("1G").absolute(raw!("1G GPA pages")),
    ]),
    chart!(LINE "root_partition_gpa_space_modifications", 20710, "modifications/s", "Root partition GPA space modifications", [
        dim("gpa").incremental(raw!("GPA Space Modifications/sec")),
    ]),
    chart!(LINE "root_partition_attached_devices", 20640, "devices", "Root partition attached devices", [
        dim("attached").absolute(raw!("Attached Devices")),
    ]),
    chart!(LINE "root_partition_deposited_pages", 20680, "pages", "Root partition deposited pages", [
        dim("gpa").absolute(raw!("Deposited Pages")),
    ]),
    chart!(LINE "root_partition_device_dma_errors", 20650, "requests", "Root partition illegal DMA requests", [
        dim("illegal_dma").absolute(raw!("Device DMA Errors")),
    ]),
    chart!(LINE "root_partition_device_interrupt_errors", 20660, "requests", "Root partition illegal interrupt requests", [
        dim("illegal_interrupt").absolute(raw!("Device Interrupt Errors")),
    ]),
    chart!(LINE "root_partition_device_interrupt_mappings", 20720, "mappings", "Root partition device interrupt mappings", [
        dim("mappings").absolute(raw!("Device Interrupt Mappings")),
    ]),
    chart!(LINE "root_partition_device_interrupt_throttle_events", 20670, "events", "Root partition throttled interrupts", [
        dim("throttling").absolute(raw!("Device Interrupt Throttle Events")),
    ]),
    chart!(LINE "root_partition_gpa_pages", 20730, "pages", "Root partition GPA pages", [
        dim("gpa").absolute(raw!("GPA Pages")),
    ]),
    chart!(LINE "root_partition_io_tlb_flush_cost", 20740, "ns", "Root partition I/O TLB flush cost", [
        dim("cost").absolute(flush_cost),
    ]),
    chart!(LINE "root_partition_io_tlb_flush", 20600, "flushes/s", "Root partition flushes of I/O TLBs", [
        dim("gpa").incremental(raw!("I/O TLB Flushes/sec")),
    ]),
    chart!(LINE "root_partition_address_space", 20630, "address spaces", "Root partition address spaces in the virtual TLB", [
        dim("address_spaces").absolute(raw!("Address Spaces")),
    ]),
    chart!(LINE "root_partition_recommended_virtual_tlb_size", 20750, "pages", "Root partition recommended virtual TLB size", [
        dim("recommended").absolute(raw!("Recommended Virtual TLB Size")),
    ]),
    chart!(LINE "root_partition_skipped_timer_ticks", 20760, "ticks", "Root partition skipped timer ticks", [
        dim("skipped").absolute(raw!("Skipped Timer Ticks")),
    ]),
    chart!(LINE "root_partition_virtual_tlb_pages", 20620, "pages", "Root partition pages used by the virtual TLB", [
        dim("used").absolute(raw!("Virtual TLB Pages")),
    ]),
    chart!(LINE "root_partition_virtual_tlb_flush_entries", 20610, "flushes/s", "Root partition flushes of entire virtual TLB", [
        dim("flushes").incremental(raw!("Virtual TLB Flush Entires/sec")),
    ]),
];

pub(super) static STORAGE_DEVICE: [ChartDef<Row>; 8] = [
    chart!(LINE "vm_storage_device_operations", 20160, "operations/s", "VM storage device IOPS", [
        dim("read").incremental(raw!("Read Count")),
        dim("write").scale(-1, 1).incremental(raw!("Write Count")),
    ]),
    chart!(AREA "vm_storage_device_bytes", 20140, "bytes/s", "VM storage device IO", [
        dim("read").incremental(raw!("Read Bytes/sec")),
        dim("write").scale(-1, 1).incremental(raw!("Write Bytes/sec")),
    ]),
    chart!(LINE "vm_storage_device_errors", 20150, "errors/s", "VM storage device errors", [
        dim("errors").incremental(raw!("Error Count")),
    ]),
    chart!(LINE "vm_storage_device_queue_length", 20161, "requests", "VM storage device queue length", [
        dim("device").scale(1, 1000).absolute(shown!("Queue Length", 1e3)),
        dim("lower").scale(1, 1000).absolute(shown!("Lower Queue Length", 1e3)),
    ]),
    chart!(LINE "vm_storage_device_latency", 20162, "seconds", "VM storage device latency", [
        dim("device").scale(1, 1000000).absolute(shown!("Latency", 1e6)),
        dim("lower").scale(1, 1000000).absolute(shown!("Lower Latency", 1e6)),
    ]),
    chart!(LINE "vm_storage_device_throughput", 20163, "transfers/s", "VM storage device throughput", [
        dim("throughput").incremental(raw!("Throughput")),
    ]),
    chart!(LINE "vm_storage_device_normalized_throughput", 20164, "transfers/s", "VM storage device normalized throughput", [
        dim("normalized").incremental(raw!("Normalized Throughput")),
    ]),
    chart!(LINE "vm_storage_device_io_quota_replenishment_rate", 20165, "quota/s", "VM storage device IO quota replenishment rate", [
        dim("replenishment").incremental(raw!("Io Quota Replenishment Rate")),
    ]),
];

pub(super) static SWITCH: [ChartDef<Row>; 14] = [
    chart!(LINE "vswitch_total_traffic", 20390, "kilobits/s", "Virtual switch total traffic", [
        dim("total").scale(8, 1000).incremental(raw!("Bytes/sec")),
    ]),
    chart!(AREA "vswitch_traffic", 20400, "kilobits/s", "Virtual switch traffic", [
        dim("received").scale(8, 1000).incremental(raw!("Bytes Received/sec")),
        dim("sent").scale(-8, 1000).incremental(raw!("Bytes Sent/sec")),
    ]),
    chart!(LINE "vswitch_total_packets", 20395, "packets/s", "Virtual switch total packets", [
        dim("total").incremental(raw!("Packets/sec")),
    ]),
    chart!(LINE "vswitch_packets", 20410, "packets/s", "Virtual switch packets", [
        dim("received").incremental(raw!("Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Packets Sent/sec")),
    ]),
    chart!(LINE "vswitch_directed_packets", 20440, "packets/s", "Virtual switch directed packets", [
        dim("received").incremental(raw!("Directed Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Directed Packets Sent/sec")),
    ]),
    chart!(LINE "vswitch_broadcast_packets", 20420, "packets/s", "Virtual switch broadcast packets", [
        dim("received").incremental(raw!("Broadcast Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Broadcast Packets Sent/sec")),
    ]),
    chart!(LINE "vswitch_multicast_packets", 20430, "packets/s", "Virtual switch multicast packets", [
        dim("received").incremental(raw!("Multicast Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Multicast Packets Sent/sec")),
    ]),
    chart!(LINE "vswitch_dropped_packets", 20460, "drops/s", "Virtual switch dropped packets", [
        dim("incoming").incremental(raw!("Dropped Packets Incoming/sec")),
        dim("outgoing").scale(-1, 1).incremental(raw!("Dropped Packets Outgoing/sec")),
    ]),
    chart!(LINE "vswitch_extensions_dropped_packets", 20470, "drops/s", "Virtual switch extensions dropped packets", [
        dim("incoming").incremental(raw!("Extensions Dropped Packets Incoming/sec")),
        dim("outgoing").scale(-1, 1).incremental(raw!("Extensions Dropped Packets Outgoing/sec")),
    ]),
    chart!(LINE "vswitch_packets_flooded", 20450, "packets/s", "Virtual switch flooded packets", [
        dim("flooded").incremental(raw!("Packets Flooded")),
    ]),
    chart!(LINE "vswitch_learned_mac_addresses", 20470, "mac addresses/s", "Virtual switch learned MAC addresses", [
        dim("learned").incremental(raw!("Learned Mac Addresses")),
    ]),
    chart!(LINE "vswitch_purged_mac_addresses", 20480, "mac addresses/s", "Virtual switch purged MAC addresses", [
        dim("purged").incremental(raw!("Purged Mac Addresses")),
    ]),
    chart!(LINE "vswitch_send_channel_moves", 20490, "moves/s", "Virtual switch send channel moves", [
        dim("moves").incremental(raw!("Number of Send Channel Moves/sec")),
    ]),
    chart!(LINE "vswitch_vmq_moves", 20500, "moves/s", "Virtual switch VMQ moves", [
        dim("moves").incremental(raw!("Number of VMQ Moves/sec")),
    ]),
];

pub(super) static NETWORK_ADAPTER: [ChartDef<Row>; 7] = [
    chart!(LINE "vm_net_interface_packets_dropped", 20130, "drops/s", "VM interface packets dropped", [
        dim("incoming").incremental(raw!("Dropped Packets Incoming/sec")),
        dim("outgoing").scale(-1, 1).incremental(raw!("Dropped Packets Outgoing/sec")),
    ]),
    chart!(LINE "vm_net_interface_packets", 20090, "packets/s", "VM interface packets", [
        dim("received").incremental(raw!("Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Packets Sent/sec")),
    ]),
    chart!(AREA "vm_net_interface_traffic", 20070, "kilobits/s", "VM interface traffic", [
        dim("received").scale(8, 1000).incremental(raw!("Bytes Received/sec")),
        dim("sent").scale(-8, 1000).incremental(raw!("Bytes Sent/sec")),
    ]),
    chart!(AREA "vm_net_interface_ipsec_traffic", 20080, "kilobits/s", "VM interface IPSec traffic", [
        dim("received").scale(8, 1000).incremental(raw!("IPsec offload Bytes Receive/sec")),
        dim("sent").scale(-8, 1000).incremental(raw!("IPsec offload Bytes Sent/sec")),
    ]),
    chart!(LINE "vm_net_interface_directed_packets", 20120, "packets/s", "VM interface directed packets", [
        dim("received").incremental(raw!("Directed Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Directed Packets Sent/sec")),
    ]),
    chart!(LINE "vm_net_interface_broadcast_packets", 20100, "packets/s", "VM interface broadcast", [
        dim("received").incremental(raw!("Broadcast Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Broadcast Packets Sent/sec")),
    ]),
    chart!(LINE "vm_net_interface_multicast_packets", 20110, "packets/s", "VM interface multicast", [
        dim("received").incremental(raw!("Multicast Packets Received/sec")),
        dim("sent").scale(-1, 1).incremental(raw!("Multicast Packets Sent/sec")),
    ]),
];

pub(super) static PROCESSOR: [ChartDef<Vm>; 2] = [
    chart!(AREA "vm_cpu_usage", 20000, "percentage", "VM CPU usage", [
        dim("usage").scale(1, 100000).incremental(|vm: &Vm| vm.total),
    ]),
    chart!(STACKED "vm_cpu_usage_by_run_context", 20010, "percentage", "VM CPU usage by run context", [
        dim("guest").scale(1, 100000).incremental(|vm: &Vm| vm.guest),
        dim("hypervisor").scale(1, 100000).incremental(|vm: &Vm| vm.hypervisor),
        dim("remote").scale(1, 100000).incremental(|vm: &Vm| vm.remote),
    ]),
];
