// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/ip_vs_stats`: two lines of titles and one of hexadecimal totals.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    Switch, dim, hex,
};

pub(super) const MODULE: ModuleDef = ModuleDef {
    module: "/proc/net/ip_vs_stats",
    own_section: "plugin:proc:/proc/net/ip_vs_stats",
    ..proc_module("/proc/net/ip_vs/stats", "ipvs", Start::Module(start))
};

#[derive(Default)]
struct Ipvs {
    connections: u64,
    packets_in: u64,
    packets_out: u64,
    bytes_in: u64,
    bytes_out: u64,
}

static CHARTS: [ChartDef<Ipvs>; 3] = [
    ChartDef {
        type_id: "ipvs",
        id: "sockets",
        family: "ipvs",
        title: "IPVS New Connections",
        units: "connections/s",
        priority: 3101,
        switch: Switch::YesNo("IPVS connections", true),
        dims: &[dim("connections").incremental(|s| s.connections.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipvs",
        id: "packets",
        family: "ipvs",
        title: "IPVS Packets",
        units: "packets/s",
        priority: 3102,
        switch: Switch::YesNo("IPVS packets", true),
        dims: &[
            dim("received").incremental(|s| s.packets_in.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|s| s.packets_out.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipvs",
        id: "net",
        family: "ipvs",
        title: "IPVS Bandwidth",
        units: "kilobits/s",
        priority: 3100,
        switch: Switch::YesNo("IPVS bandwidth", true),
        dims: &[
            dim("received")
                .scale(8, 1000)
                .incremental(|s| s.bytes_in.into()),
            dim("sent")
                .scale(-8, 1000)
                .incremental(|s| s.bytes_out.into()),
        ],
        ..ChartDef::AREA
    },
];

struct IpVs {
    file: KeptFile,
    charts: Charts<Ipvs>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let charts = env.table(&CHARTS).charts(Instance::default());
    Ok(Box::new(IpVs {
        file: KeptFile::open(env.path("filename to monitor", "/proc/net/ip_vs_stats"))?,
        charts,
    }))
}

impl Module for IpVs {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(",:|");
        let totals = self.file.read()?.lines().nth(2);
        let Some(totals) = totals.and_then(|line| WORDS.first::<5>(line)) else {
            return Err(Failure::disable("ip_vs_stats has no line of totals"));
        };
        let [connections, packets_in, packets_out, bytes_in, bytes_out] = totals.map(hex);
        self.charts.update(
            cx,
            &Ipvs {
                connections,
                packets_in,
                packets_out,
                bytes_in,
                bytes_out,
            },
        );
        Ok(())
    }
}
