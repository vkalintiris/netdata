// SPDX-License-Identifier: GPL-3.0-or-later
//! What only Linux has: the Functions of its modules, and the cost of reading its files.

use std::{hint::black_box, time::Duration};

use nd_collect::{
    Attribute, KeptFile, Setup,
    modules::linux::{
        functions::{BlockDevicesTable, MountPointsTable, cgroups_table},
        network_protocols::{Reader, Sample, reply},
    },
};

use super::measure;

pub struct Functions {
    protocols: Reader,
    latest: Sample,
}

impl Functions {
    pub fn new(setup: &Setup) -> Self {
        Self {
            protocols: Reader::new(&setup.host_prefix),
            latest: Sample::default(),
        }
    }
    pub fn sample(&mut self, now: Duration) {
        self.latest = self.protocols.sample(|| now);
    }
    pub fn tables(&self, setup: &Setup, now: i64) -> Vec<(&'static str, Vec<u8>)> {
        let cgroups = |services| cgroups_table(setup, services, "compare", now);
        vec![
            (
                "block-devices",
                BlockDevicesTable::read(setup).to_json("compare", now),
            ),
            (
                "mount-points",
                MountPointsTable::read(setup).to_json("compare", now),
            ),
            ("network-protocols", reply(&self.latest, false).body),
            ("containers-vms", cgroups(false)),
            ("systemd-services", cgroups(true)),
        ]
    }
}

pub fn cost_of_files() {
    for path in ["/proc/loadavg", "/proc/meminfo", "/proc/net/dev"] {
        let mut file = KeptFile::open(path).expect("the file");
        measure(&format!("reading {path}, kept open"), 1, || {
            black_box(file.read().expect("the content"));
        });
    }
    for keep in [false, true] {
        let mut file = Attribute::new("/sys/class/net/lo/mtu").keep_open(keep);
        measure(&format!("an attribute, kept open: {keep}"), 1, || {
            black_box(file.number(Duration::ZERO));
        });
    }
}
