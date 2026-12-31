// SPDX-License-Identifier: GPL-3.0-or-later
//! The Functions `containers-vms` and `systemd-services`: one row for each enabled cgroup, with the last stored values of
//! its charts.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};

use nd_text::{
    JsonOptions, JsonWriter,
    fields::{self, Field, FieldOptions, FieldSort, FieldTransform, FieldType},
};

use crate::modules::linux::ContainerInterface;
use crate::{
    Charts, Reading, Setup,
    function_table::{bar_column, charts, columns, text_column},
};

use super::{
    charts::Sample,
    record::{Cgroup, Orchestrator},
};

pub(crate) const CONTAINERS_HELP: &str = "Lists active containers and cgroups with resource usage including CPU, memory, disk I/O, and network traffic.";
pub(crate) const SERVICES_HELP: &str = "Shows systemd service cgroups with their process counts and resource consumption (CPU, memory, I/O).";

/// What the collector publishes of one cgroup.
pub(crate) struct Row {
    name: String,
    service: bool,
    kubernetes: bool,
    pids: Reading,
    /// User and system.
    cpu: [Reading; 2],
    throttled: Arc<AtomicU64>,
    ram: Reading,
    /// Read and write, of all I/O and of the throttled one.
    io: [Reading; 2],
    throttle_io: [Reading; 2],
    interfaces: Vec<Arc<ContainerInterface>>,
}

impl Row {
    /// A row without any value, for tests of what happens to rows.
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self {
            name: "box".into(),
            service: false,
            kubernetes: false,
            pids: Reading::NONE,
            cpu: [Reading::NONE, Reading::NONE],
            throttled: Arc::default(),
            ram: Reading::NONE,
            io: [Reading::NONE, Reading::NONE],
            throttle_io: [Reading::NONE, Reading::NONE],
            interfaces: Vec::new(),
        }
    }

    pub(super) fn new(cgroup: &Cgroup, of: &Charts<Sample>, throttled: Arc<AtomicU64>) -> Self {
        // contexts as the tables have them
        let context = |container: &'static str, service: &'static str| {
            if cgroup.service { service } else { container }
        };
        let read = |context: &str, dimension: &str| of.reading(context, dimension);
        let pair = |context: &str, [one, two]: [&str; 2]| [read(context, one), read(context, two)];
        Self {
            name: cgroup.name.clone(),
            service: cgroup.service,
            kubernetes: cgroup.orchestrator == Orchestrator::Kubernetes,
            pids: read(
                context("{}cgroup.pids_current", "systemd.service.pids.current"),
                "pids",
            ),
            cpu: pair(
                context("{}cgroup.cpu", "systemd.service.cpu.utilization"),
                ["user", "system"],
            ),
            throttled,
            ram: read(
                context("{}cgroup.mem_usage", "systemd.service.memory.usage"),
                "ram",
            ),
            io: pair(
                context("{}cgroup.io", "systemd.service.disk.io"),
                ["read", "write"],
            ),
            throttle_io: pair(
                context("{}cgroup.throttle_io", "systemd.service.disk.throttle.io"),
                ["read", "write"],
            ),
            interfaces: cgroup.interfaces.iter().map(|(_, i)| i.clone()).collect(),
        }
    }

    /// The throttled figures are preferred when there is a chart of them.
    fn disk(&self, direction: usize) -> f64 {
        let throttled = self.throttle_io.get(direction);
        let chosen = throttled
            .filter(|reading| !reading.is_none())
            .or_else(|| self.io.get(direction));
        // the chart is in KiB/s
        chosen.map_or(f64::NAN, |reading| (reading.get() / 1024.0).abs())
    }

    /// Megabits per second received and sent; NaN while no interface says.
    fn traffic(&self) -> [f64; 2] {
        let mut sums = [f64::NAN; 2];
        for interface in &self.interfaces {
            let (received, sent) = interface.traffic();
            for (sum, value) in sums.iter_mut().zip([received, sent]) {
                if !value.is_nan() {
                    *sum = if sum.is_nan() { value } else { *sum + value };
                }
            }
        }
        sums.map(|sum| sum / 1000.0)
    }

    /// The numbers of the row, in the order of the columns.
    fn numbers(&self) -> Vec<f64> {
        let [user, system] = &self.cpu;
        let mut numbers = vec![self.pids.get().abs(), user.get() + system.get()];
        if !self.service {
            numbers.push(self.throttled.load(Relaxed) as f64);
        }
        numbers.extend([self.ram.get().abs(), self.disk(0), self.disk(1)]);
        if !self.service {
            let [received, sent] = self.traffic();
            numbers.extend([received, sent]);
        }
        numbers
    }
}

/// A column of numbers: key, name, units, decimal points.
type Column = (&'static str, &'static str, &'static str, usize);

const CPU: Column = ("CPU", "CPU Usage", "%", 2);
const RAM: Column = ("RAM", "RAM Usage", "MiB", 2);
const READS: Column = ("Reads", "Disk Read Data", "MiB", 2);
const WRITES: Column = ("Writes", "Disk Written Data", "MiB", 2);
const PIDS: Column = (
    "PIDs",
    "Number of Processes Currently in the CGROUP",
    "pids",
    0,
);

const CONTAINER_COLUMNS: [Column; 8] = [
    PIDS,
    CPU,
    ("CPU Throttling", "CPU Throttled Runnable Periods", "%", 0),
    RAM,
    READS,
    WRITES,
    ("Received", "Network Traffic Received", "Mbps", 2),
    ("Sent", "Network Traffic Sent ", "Mbps", 2),
];
const SERVICE_COLUMNS: [Column; 5] = [PIDS, CPU, RAM, READS, WRITES];

fn field<'a>((key, name, units, decimals): Column, max: f64, visible: bool) -> Field<'a> {
    let bar = bar_column(key, name, units, max, visible);
    let bar = Field {
        decimal_points: decimals,
        ..bar
    };
    if key == PIDS.0 {
        // a count and not a bar
        Field {
            kind: FieldType::Integer,
            visual: Field::default().visual,
            transform: FieldTransform::Number,
            sort: FieldSort {
                descending: true,
                fixed: false,
            },
            ..bar
        }
    } else {
        bar
    }
}

/// The answer of `systemd-services` when `services`, of `containers-vms` otherwise. `now` is in seconds since the epoch.
pub(crate) fn table(setup: &Setup, services: bool, hostname: &str, now: i64) -> Vec<u8> {
    let in_kubernetes = setup.shared.cgroups.snapshot().in_kubernetes;
    let rows = setup.shared.cgroup_rows.rows();
    let (help, of): (_, &[Column]) = if services {
        (SERVICES_HELP, &SERVICE_COLUMNS)
    } else {
        (CONTAINERS_HELP, &CONTAINER_COLUMNS)
    };

    let mut json = JsonWriter::new(JsonOptions::default());
    fields::table_begin(&mut json, Some(hostname), 1, help);
    let mut max = vec![0.0_f64; of.len()];
    json.member_add_array("data");
    for row in rows.iter().filter(|row| row.service == services) {
        json.add_array_item_array();
        json.add_array_item_string(&row.name);
        if !services {
            json.add_array_item_string(if row.kubernetes { "k8s" } else { "cgroup" });
        }
        for (value, max) in row.numbers().into_iter().zip(&mut max) {
            json.add_array_item_double(value);
            // NaN is not larger than anything
            *max = max.max(value);
        }
        json.array_close();
    }
    json.array_close();

    let first = FieldOptions {
        unique_key: true,
        visible: true,
        sticky: true,
        full_width: true,
        ..FieldOptions::default()
    };
    let name = if services {
        "Systemd Service Name"
    } else {
        "CGROUP Name"
    };
    let mut all = vec![text_column("Name", name, first)];
    if !services {
        let visible = FieldOptions {
            visible: true,
            ..FieldOptions::default()
        };
        all.push(text_column("Kind", "CGROUP Kind", visible));
    }
    all.extend(of.iter().zip(max).map(|(column, max)| {
        let visible = column.0 != "CPU Throttling" || in_kubernetes;
        field(*column, max, visible)
    }));
    columns(&mut json, &all);
    json.member_add_string("default_sort_column", "CPU");

    let shown: &[(&str, &[&str])] = if services {
        &[("CPU", &["CPU"]), ("Memory", &["RAM"])]
    } else {
        &[
            ("CPU", &["CPU"]),
            ("Memory", &["RAM"]),
            ("Traffic", &["Received", "Sent"]),
        ]
    };
    charts(&mut json, shown, &[("CPU", "Name"), ("Memory", "Name")]);
    if !services {
        json.member_add_object("group_by");
        json.member_add_object("Kind");
        json.member_add_string("name", "Kind");
        json.member_add_array("columns");
        json.add_array_item_string("Kind");
        json.array_close();
        json.object_close();
        json.object_close();
    }
    fields::finalize_with_expiry(json, now + 1)
}
