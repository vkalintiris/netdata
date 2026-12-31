// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/stat/synproxy`: a line of titles, then hexadecimal counters for each CPU.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Module, ModuleDef, Separators, Start,
    Switch, Toggle, dim, hex,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/stat/synproxy", "synproxy", Start::Module(start));

/// The sums over the CPUs.
#[derive(Default)]
struct Synproxy {
    syn_received: u64,
    cookie_invalid: u64,
    cookie_valid: u64,
    cookie_retransmits: u64,
    reopened: u64,
}

static CHARTS: [ChartDef<Synproxy>; 3] = [
    ChartDef {
        type_id: "netfilter",
        id: "synproxy_syn_received",
        family: "synproxy",
        title: "SYNPROXY SYN Packets received",
        units: "packets/s",
        priority: 8751,
        switch: Switch::OnDemand("SYNPROXY SYN received", Toggle::Auto),
        dims: &[dim("received").incremental(|s| s.syn_received.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netfilter",
        id: "synproxy_conn_reopened",
        family: "synproxy",
        title: "SYNPROXY Connections Reopened",
        units: "connections/s",
        priority: 8753,
        switch: Switch::OnDemand("SYNPROXY connections reopened", Toggle::Auto),
        dims: &[dim("reopened").incremental(|s| s.reopened.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netfilter",
        id: "synproxy_cookies",
        family: "synproxy",
        title: "SYNPROXY TCP Cookies",
        units: "cookies/s",
        priority: 8752,
        switch: Switch::OnDemand("SYNPROXY cookies", Toggle::Auto),
        dims: &[
            dim("valid").incremental(|s| s.cookie_valid.into()),
            dim("invalid")
                .scale(-1, 1)
                .incremental(|s| s.cookie_invalid.into()),
            dim("retransmits").incremental(|s| s.cookie_retransmits.into()),
        ],
        ..ChartDef::LINE
    },
];

struct Stat {
    file: KeptFile,
    charts: Charts<Synproxy>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let charts = env.table(&CHARTS).charts(Instance::default());
    Ok(Box::new(Stat {
        file: KeptFile::open(env.path("filename to monitor", "/proc/net/stat/synproxy"))?,
        charts,
    }))
}

impl Module for Stat {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(",:|");
        let text = self.file.read()?;
        if text.lines().nth(1).is_none() {
            return Err(Failure::disable("synproxy has no lines of counters"));
        }
        let mut total = Synproxy::default();
        for line in text.lines().skip(1) {
            let Some([_entries, counters @ ..]) = WORDS.first::<6>(line) else {
                continue;
            };
            let [syn, invalid, valid, retransmits, reopened] = counters.map(hex);
            let add = |sum: &mut u64, value| *sum = sum.wrapping_add(value);
            add(&mut total.syn_received, syn);
            add(&mut total.cookie_invalid, invalid);
            add(&mut total.cookie_valid, valid);
            add(&mut total.cookie_retransmits, retransmits);
            add(&mut total.reopened, reopened);
        }
        self.charts.update(cx, &total);
        Ok(())
    }
}
