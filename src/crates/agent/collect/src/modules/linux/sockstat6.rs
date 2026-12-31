// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/sockstat6`.

use super::proc_module;
use super::sockstat::read_sections;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Key, Keys, Module, ModuleDef, Start,
    Switch, Toggle, dim,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/sockstat6", "sockstat6", Start::Module(start));

#[derive(Default)]
struct Sockets {
    tcp: u64,
    udp: u64,
    udp_lite: u64,
    /// The file lists UDP-Lite; Linux 7.1 removed it.
    udp_lite_listed: bool,
    raw: u64,
    frag: u64,
}

const TCP: &[Key<Sockets>] = &[("inuse", |s, v| s.tcp = v)];
const UDP: &[Key<Sockets>] = &[("inuse", |s, v| s.udp = v)];
const UDP_LITE: &[Key<Sockets>] = &[("inuse", |s, v| s.udp_lite = v)];
const RAW: &[Key<Sockets>] = &[("inuse", |s, v| s.raw = v)];
const FRAG: &[Key<Sockets>] = &[("inuse", |s, v| s.frag = v)];

static CHARTS: [ChartDef<Sockets>; 5] = [
    ChartDef {
        type_id: "ipv6",
        id: "sockstat6_tcp_sockets",
        family: "tcp6",
        title: "IPv6 TCP Sockets",
        units: "sockets",
        priority: 6140,
        switch: Switch::OnDemand("ipv6 TCP sockets", Toggle::Auto),
        dims: &[dim("inuse").absolute(|s| s.tcp.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "sockstat6_udp_sockets",
        family: "udp6",
        title: "IPv6 UDP Sockets",
        units: "sockets",
        priority: 6215,
        switch: Switch::OnDemand("ipv6 UDP sockets", Toggle::Auto),
        dims: &[dim("inuse").absolute(|s| s.udp.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "sockstat6_udplite_sockets",
        family: "udplite6",
        title: "IPv6 UDPLITE Sockets",
        units: "sockets",
        priority: 6265,
        switch: Switch::OnDemand("ipv6 UDPLITE sockets", Toggle::Auto),
        when: Some(|s| s.udp_lite_listed),
        dims: &[dim("inuse").absolute(|s| s.udp_lite.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "sockstat6_raw_sockets",
        family: "raw6",
        title: "IPv6 RAW Sockets",
        units: "sockets",
        priority: 6400,
        switch: Switch::OnDemand("ipv6 RAW sockets", Toggle::Auto),
        dims: &[dim("inuse").absolute(|s| s.raw.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "ipv6",
        id: "sockstat6_frag_sockets",
        family: "fragments6",
        title: "IPv6 FRAG Sockets",
        units: "fragments",
        priority: 6360,
        switch: Switch::OnDemand("ipv6 FRAG sockets", Toggle::Auto),
        dims: &[dim("inuse").absolute(|s| s.frag.into())],
        ..ChartDef::LINE
    },
];

struct Sockstat6 {
    file: KeptFile,
    sections: [(&'static str, Keys<Sockets>); 5],
    sockets: Sockets,
    charts: Charts<Sockets>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let charts = env.table(&CHARTS).charts(Instance::default());
    Ok(Box::new(Sockstat6 {
        file: KeptFile::open(env.path("filename to monitor", "/proc/net/sockstat6"))?,
        sections: [
            ("TCP6", Keys::new(TCP)),
            ("UDP6", Keys::new(UDP)),
            ("UDPLITE6", Keys::new(UDP_LITE)),
            ("RAW6", Keys::new(RAW)),
            ("FRAG6", Keys::new(FRAG)),
        ],
        sockets: Sockets::default(),
        charts,
    }))
}

impl Module for Sockstat6 {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let text = self.file.read()?;
        self.sockets.udp_lite_listed = text.contains("UDPLITE6:");
        read_sections(&mut self.sections, &mut self.sockets, text);
        self.charts.update(cx, &self.sockets);
        Ok(())
    }
}
