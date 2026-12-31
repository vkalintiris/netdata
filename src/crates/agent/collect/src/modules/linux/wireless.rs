// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/wireless`.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Devices, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators,
    Start, Switch, Table, Toggle, Value, decimal, dim, hex, number,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/wireless", "wireless", Start::Module(start));

struct Link {
    status: u64,
    quality: f64,
    level: f64,
    noise: f64,
    /// nwid, crypt, frag, retry, misc
    discarded: [u64; 5],
    missed_beacons: u64,
}

const QUALITY: Switch = Switch::OnDemand("quality for all interfaces", Toggle::Auto);

static CHARTS: [ChartDef<Link>; 6] = [
    ChartDef {
        type_id: "wireless",
        id: "{}_status",
        context: "wireless.status",
        family: "{}",
        title: "Internal status reported by interface.",
        units: "status",
        priority: 7110,
        switch: Switch::OnDemand("status for all interfaces", Toggle::Auto),
        dims: &[dim("status").absolute(|l| l.status.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "wireless",
        id: "{}_link_quality",
        context: "wireless.link_quality",
        family: "{}",
        title: "Overall quality of the link. This is an aggregate value, and depends on the driver and hardware.",
        units: "value",
        priority: 7111,
        switch: QUALITY,
        dims: &[dim("link_quality").absolute(|l| Value::scaled(l.quality, 1.0))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "wireless",
        id: "{}_signal_level",
        context: "wireless.signal_level",
        family: "{}",
        title: "The signal level is the wireless signal power level received by the wireless client. The closer the value is to 0, the stronger the signal.",
        units: "dBm",
        priority: 7112,
        switch: QUALITY,
        dims: &[dim("signal_level").absolute(|l| Value::scaled(l.level, 1.0))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "wireless",
        id: "{}_noise_level",
        context: "wireless.noise_level",
        family: "{}",
        title: "The noise level indicates the amount of background noise in your environment. The closer the value to 0, the greater the noise level.",
        units: "dBm",
        priority: 7113,
        switch: QUALITY,
        dims: &[dim("noise_level").absolute(|l| Value::scaled(l.noise, 1.0))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "wireless",
        id: "{}_discarded_packets",
        context: "wireless.discarded_packets",
        family: "{}",
        title: "Packet discarded in the wireless adapter due to \"wireless\" specific problems.",
        units: "packets/s",
        priority: 7114,
        switch: Switch::OnDemand("discarded packets for all interfaces", Toggle::Auto),
        dims: &[
            dim("nwid").incremental(|l| l.discarded[0].into()),
            dim("crypt").incremental(|l| l.discarded[1].into()),
            dim("frag").incremental(|l| l.discarded[2].into()),
            dim("retry").incremental(|l| l.discarded[3].into()),
            dim("misc").incremental(|l| l.discarded[4].into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "wireless",
        id: "{}_missed_beacon",
        context: "wireless.missed_beacons",
        family: "{}",
        title: "Number of missed beacons.",
        units: "frames/s",
        priority: 7115,
        switch: Switch::OnDemand("missed beacon for all interface", Toggle::Auto),
        dims: &[dim("missed_beacons").incremental(|l| l.missed_beacons.into())],
        ..ChartDef::LINE
    },
];

struct Wireless {
    file: KeptFile,
    table: Table<Link>,
    links: Devices<String, Charts<Link>>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/net/wireless");
    Ok(Box::new(Wireless {
        table: env.table(&CHARTS),
        file: KeptFile::open(path)?,
        links: Devices::default(),
    }))
}

impl Module for Wireless {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(",|");
        let Self { file, table, links } = self;
        links.scan(|links| {
            for line in file.read()?.lines().skip(2) {
                let Some([name, status, rest @ ..]) = WORDS.first::<11>(line) else {
                    continue;
                };
                let [quality, level, noise, discarded @ .., beacons] = rest;
                let name = name.strip_suffix(':').unwrap_or(name);
                let charts = links.visit(name, || {
                    table.charts(Instance::new(name).label("device", name))
                });
                charts.update(
                    cx,
                    &Link {
                        // the kernel prints it in hexadecimal; the other numbers are decimal
                        status: hex(status),
                        quality: decimal(quality),
                        level: decimal(level),
                        noise: decimal(noise),
                        discarded: discarded.map(number),
                        missed_beacons: number(beacons),
                    },
                );
            }
            Ok(())
        })
    }
}
