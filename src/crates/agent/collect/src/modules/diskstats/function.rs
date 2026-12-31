// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `block-devices`.

use nd_text::{JsonOptions, JsonWriter, fields};

use crate::{
    Reading, Setup,
    function_table::{bar_column, charts, columns, text_column},
};

pub(crate) const HELP: &str = "Displays block device I/O statistics including read/write throughput, operations, latency, and utilization.";

/// The dimensions that a row shows, as `(context, dimension)`.
pub(super) const DIMENSIONS: [(&str, &str); 13] = [
    ("disk.io", "reads"),
    ("disk.io", "writes"),
    ("disk.util", "utilization"),
    ("disk.busy", "busy"),
    ("disk.backlog", "backlog"),
    ("disk.ops", "reads"),
    ("disk.ops", "writes"),
    ("disk.iotime", "reads"),
    ("disk.iotime", "writes"),
    ("disk.await", "reads"),
    ("disk.await", "writes"),
    ("disk.avgsz", "reads"),
    ("disk.avgsz", "writes"),
];

/// What the module publishes for one disk.
pub(crate) struct Source {
    pub device: String,
    pub kind: &'static str,
    pub id: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    /// As [`DIMENSIONS`].
    pub readings: [Reading; 13],
}

/// One row. The numbers are not negative, and NaN when the disk does not have them.
#[derive(Clone, Debug)]
pub struct BlockDevice {
    pub device: String,
    pub kind: &'static str,
    pub id: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    /// MiB/s.
    pub read: f64,
    pub written: f64,
    pub total: f64,
    pub busy_percent: f64,
    /// Milliseconds.
    pub busy: f64,
    pub backlog: f64,
    /// Operations/s.
    pub reads: f64,
    pub writes: f64,
    /// Milliseconds/s.
    pub reads_time: f64,
    pub writes_time: f64,
    /// Milliseconds/operation.
    pub read_average_time: f64,
    pub write_average_time: f64,
    /// KiB/operation.
    pub read_average_size: f64,
    pub write_average_size: f64,
}

impl BlockDevice {
    fn new(source: &Source) -> Self {
        let [
            read,
            written,
            busy_percent,
            busy,
            backlog,
            reads,
            writes,
            reads_time,
            writes_time,
            read_average_time,
            write_average_time,
            read_average_size,
            write_average_size,
        ] = source.readings.each_ref().map(|r| r.get().abs());
        // the chart is in KiB/s
        let (read, written) = (read / 1024.0, written / 1024.0);
        Self {
            device: source.device.clone(),
            kind: source.kind,
            id: source.id.clone(),
            model: source.model.clone(),
            serial: source.serial.clone(),
            read,
            written,
            total: read + written,
            busy_percent,
            busy,
            backlog,
            reads,
            writes,
            reads_time,
            writes_time,
            read_average_time,
            write_average_time,
            read_average_size,
            write_average_size,
        }
    }

    /// In the order of the columns.
    fn numbers(&self) -> [f64; 14] {
        [
            self.read,
            self.written,
            self.total,
            self.busy_percent,
            self.busy,
            self.backlog,
            self.reads,
            self.writes,
            self.reads_time,
            self.writes_time,
            self.read_average_time,
            self.write_average_time,
            self.read_average_size,
            self.write_average_size,
        ]
    }
}

/// Key, name and units of the columns of numbers.
const NUMBERS: [(&str, &str, &str); 14] = [
    ("Read", "Data Read from Device", "MiB"),
    ("Written", "Data Writen to Device", "MiB"),
    ("Total", "Data Transferred to and from Device", "MiB"),
    ("Busy%", "Disk Busy Percentage", "%"),
    ("Busy", "Disk Busy Time", "milliseconds"),
    ("Backlog", "Disk Backlog", "milliseconds"),
    ("Reads", "Completed Read Operations", "ops"),
    ("Writes", "Completed Write Operations", "ops"),
    ("ReadsTime", "Read Operations Time", "milliseconds"),
    ("WritesTime", "Write Operations Time", "milliseconds"),
    (
        "ReadAvgTime",
        "Average Read Operation Service Time",
        "milliseconds",
    ),
    (
        "WriteAvgTime",
        "Average Write Operation Service Time",
        "milliseconds",
    ),
    ("ReadAvgSz", "Average Read Operation Size", "KiB"),
    ("WriteAvgSz", "Average Write Operation Size", "KiB"),
];

/// The table of `block-devices`.
#[derive(Clone, Debug, Default)]
pub struct BlockDevicesTable {
    pub rows: Vec<BlockDevice>,
}

impl BlockDevicesTable {
    /// The disks now.
    pub fn read(setup: &Setup) -> Self {
        let sources = setup.shared.block_devices.rows();
        Self {
            rows: sources.iter().map(|s| BlockDevice::new(s)).collect(),
        }
    }

    /// The answer of the Function. `now` is in seconds since the epoch.
    pub fn to_json(&self, hostname: &str, now: i64) -> Vec<u8> {
        let mut json = JsonWriter::new(JsonOptions::default());
        fields::table_begin(&mut json, Some(hostname), 1, HELP);
        let mut max = [0.0_f64; 14];
        json.member_add_array("data");
        for row in &self.rows {
            json.add_array_item_array();
            json.add_array_item_string(&row.device);
            json.add_array_item_string(row.kind);
            for text in [&row.id, &row.model, &row.serial] {
                json.add_array_item_string_opt(text.as_deref());
            }
            for (value, max) in row.numbers().into_iter().zip(&mut max) {
                json.add_array_item_double(value);
                // NaN is not larger than anything
                *max = max.max(value);
            }
            json.array_close();
        }
        json.array_close();

        let unique = fields::FieldOptions {
            unique_key: true,
            ..Default::default()
        };
        let first = fields::FieldOptions {
            visible: true,
            sticky: true,
            ..unique
        };
        let mut all = vec![
            text_column("Device", "Device Name", first),
            text_column("Type", "Device Type", unique),
            text_column("ID", "Device ID", unique),
            text_column("Model", "Device Model", unique),
            text_column("Serial", "Device Serial Number", unique),
        ];
        all.extend(
            NUMBERS.iter().zip(max).map(|((key, name, units), max)| {
                bar_column(key, name, units, max, *key != "Total")
            }),
        );
        columns(&mut json, &all);
        json.member_add_string("default_sort_column", "Total");
        charts(
            &mut json,
            &[("IO", &["Read", "Written"]), ("Busy", &["Busy"])],
            &[("IO", "Device"), ("Busy", "Device")],
        );
        json.member_add_object("group_by");
        json.member_add_object("Type");
        json.member_add_string("name", "Type");
        json.member_add_array("columns");
        json.add_array_item_string("Type");
        json.array_close();
        json.object_close();
        json.object_close();
        fields::finalize_with_expiry(json, now + 1)
    }
}
