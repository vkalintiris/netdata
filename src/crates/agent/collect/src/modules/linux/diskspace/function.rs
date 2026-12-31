// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `mount-points`.

use nd_text::{JsonOptions, JsonWriter, fields};

use crate::{
    Reading, Setup,
    function_table::{bar_column, charts, columns, text_column},
};

pub(crate) const HELP: &str = "Displays filesystem mount points with space utilization, available capacity, and inode usage statistics.";

/// What the module publishes for one mount point. The readings are avail, used and reserved of the space, then of the
/// inodes.
pub(crate) struct Source {
    pub mount_point: String,
    pub filesystem: String,
    pub root: String,
    pub readings: [Reading; 6],
}

/// One row. The numbers are not negative, and NaN when the mount point does not have them.
#[derive(Clone, Debug)]
pub struct MountPoint {
    pub mount_point: String,
    pub filesystem: String,
    pub root: String,
    pub used_percent: f64,
    /// GiB.
    pub available: f64,
    pub used: f64,
    pub reserved: f64,
    pub inodes_used_percent: f64,
    pub inodes_available: f64,
    pub inodes_used: f64,
    pub inodes_reserved: f64,
}

/// NaN when one of them is.
fn percent(used: f64, available: f64) -> f64 {
    let all = used + available;
    if all.is_nan() {
        f64::NAN
    } else if all > 0.0 {
        used * 100.0 / all
    } else {
        0.0
    }
}

impl MountPoint {
    fn new(source: &Source) -> Self {
        let [
            available,
            used,
            reserved,
            inodes_available,
            inodes_used,
            inodes_reserved,
        ] = source.readings.each_ref().map(|r| r.get().abs());
        Self {
            mount_point: source.mount_point.clone(),
            filesystem: source.filesystem.clone(),
            root: source.root.clone(),
            used_percent: percent(used, available),
            available,
            used,
            reserved,
            inodes_used_percent: percent(inodes_used, inodes_available),
            inodes_available,
            inodes_used,
            inodes_reserved,
        }
    }

    /// In the order of the columns.
    fn numbers(&self) -> [f64; 8] {
        [
            self.used_percent,
            self.available,
            self.used,
            self.reserved,
            self.inodes_used_percent,
            self.inodes_available,
            self.inodes_used,
            self.inodes_reserved,
        ]
    }
}

/// Key, name, units and visibility of the columns of numbers.
const NUMBERS: [(&str, &str, &str, bool); 8] = [
    ("Used%", "Space Utilization", "%", true),
    ("Avail", "Space Avail", "GiB", true),
    ("Used", "Space Used", "GiB", true),
    ("Reserved", "Space Reserved for root", "GiB", true),
    ("iUsed%", "Inodes Utilization", "%", false),
    ("iAvail", "Inodes Avail", "inodes", false),
    ("iUsed", "Inodes Used", "inodes", false),
    ("iReserved", "Inodes Reserved for root", "inodes", false),
];

/// The table of `mount-points`.
#[derive(Clone, Debug, Default)]
pub struct MountPointsTable {
    pub rows: Vec<MountPoint>,
}

impl MountPointsTable {
    /// The mount points now.
    pub fn read(setup: &Setup) -> Self {
        let sources = setup.shared.mount_points.rows();
        Self {
            rows: sources.iter().map(|s| MountPoint::new(s)).collect(),
        }
    }

    /// The answer of the Function. `now` is in seconds since the epoch.
    pub fn to_json(&self, hostname: &str, now: i64) -> Vec<u8> {
        let mut json = JsonWriter::new(JsonOptions::default());
        fields::table_begin(&mut json, Some(hostname), 1, HELP);
        let mut max = [0.0_f64; 8];
        json.member_add_array("data");
        for row in &self.rows {
            json.add_array_item_array();
            for text in [&row.mount_point, &row.filesystem, &row.root] {
                json.add_array_item_string(text);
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
        let shown = fields::FieldOptions {
            visible: true,
            ..unique
        };
        let first = fields::FieldOptions {
            sticky: true,
            full_width: true,
            ..shown
        };
        let mut all = vec![
            text_column("Mountpoint", "Mountpoint Name", first),
            text_column("Filesystem", "Mountpoint Filesystem", shown),
            text_column("Root", "Mountpoint Root", unique),
        ];
        all.extend(
            NUMBERS
                .iter()
                .zip(max)
                .map(|((key, name, units, visible), max)| {
                    bar_column(key, name, units, max, *visible)
                }),
        );
        columns(&mut json, &all);
        json.member_add_string("default_sort_column", "Used%");
        charts(
            &mut json,
            &[
                ("Utilization", &["Used%"]),
                ("Usage", &["Avail", "Used", "Reserved"]),
                ("Inodes", &["iAvail", "iUsed", "iReserved"]),
            ],
            &[("Utilization", "Mountpoint"), ("Usage", "Mountpoint")],
        );
        fields::finalize_with_expiry(json, now + 1)
    }
}
