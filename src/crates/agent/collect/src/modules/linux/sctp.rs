// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/sctp/snmp`.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Key, Keys, Module, ModuleDef,
    Separators, Start, Switch, Toggle, dim,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/sctp/snmp", "sctp", Start::Module(start));

#[derive(Default)]
struct Sctp {
    curr_estab: u64,
    active_estabs: u64,
    passive_estabs: u64,
    aborteds: u64,
    shutdowns: u64,
    in_sctp_packs: u64,
    out_sctp_packs: u64,
    out_of_blues: u64,
    checksum_errors: u64,
    reasm_usr_msgs: u64,
    frag_usr_msgs: u64,
    in_ctrl_chunks: u64,
    in_order_chunks: u64,
    in_unorder_chunks: u64,
    out_ctrl_chunks: u64,
    out_order_chunks: u64,
    out_unorder_chunks: u64,
}

const KEYS: &[Key<Sctp>] = &[
    ("SctpCurrEstab", |s, v| s.curr_estab = v),
    ("SctpActiveEstabs", |s, v| s.active_estabs = v),
    ("SctpPassiveEstabs", |s, v| s.passive_estabs = v),
    ("SctpAborteds", |s, v| s.aborteds = v),
    ("SctpShutdowns", |s, v| s.shutdowns = v),
    ("SctpInSCTPPacks", |s, v| s.in_sctp_packs = v),
    ("SctpOutSCTPPacks", |s, v| s.out_sctp_packs = v),
    ("SctpOutOfBlues", |s, v| s.out_of_blues = v),
    ("SctpChecksumErrors", |s, v| s.checksum_errors = v),
    ("SctpReasmUsrMsgs", |s, v| s.reasm_usr_msgs = v),
    ("SctpFragUsrMsgs", |s, v| s.frag_usr_msgs = v),
    ("SctpInCtrlChunks", |s, v| s.in_ctrl_chunks = v),
    ("SctpInOrderChunks", |s, v| s.in_order_chunks = v),
    ("SctpInUnorderChunks", |s, v| s.in_unorder_chunks = v),
    ("SctpOutCtrlChunks", |s, v| s.out_ctrl_chunks = v),
    ("SctpOutOrderChunks", |s, v| s.out_order_chunks = v),
    ("SctpOutUnorderChunks", |s, v| s.out_unorder_chunks = v),
];

static CHARTS: [ChartDef<Sctp>; 6] = [
    ChartDef {
        type_id: "sctp",
        id: "established",
        family: "associations",
        title: "SCTP current total number of established associations",
        units: "associations",
        priority: 7000,
        switch: Switch::OnDemand("established associations", Toggle::Auto),
        dims: &[dim("SctpCurrEstab")
            .named("established")
            .absolute(|s| s.curr_estab.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "sctp",
        id: "transitions",
        family: "transitions",
        title: "SCTP Association Transitions",
        units: "transitions/s",
        priority: 7010,
        switch: Switch::OnDemand("association transitions", Toggle::Auto),
        dims: &[
            dim("SctpActiveEstabs")
                .named("active")
                .incremental(|s| s.active_estabs.into()),
            dim("SctpPassiveEstabs")
                .named("passive")
                .incremental(|s| s.passive_estabs.into()),
            dim("SctpAborteds")
                .named("aborted")
                .scale(-1, 1)
                .incremental(|s| s.aborteds.into()),
            dim("SctpShutdowns")
                .named("shutdown")
                .scale(-1, 1)
                .incremental(|s| s.shutdowns.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "sctp",
        id: "packets",
        family: "packets",
        title: "SCTP Packets",
        units: "packets/s",
        priority: 7020,
        switch: Switch::OnDemand("packets", Toggle::Auto),
        dims: &[
            dim("SctpInSCTPPacks")
                .named("received")
                .incremental(|s| s.in_sctp_packs.into()),
            dim("SctpOutSCTPPacks")
                .named("sent")
                .scale(-1, 1)
                .incremental(|s| s.out_sctp_packs.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "sctp",
        id: "packet_errors",
        family: "packets",
        title: "SCTP Packet Errors",
        units: "packets/s",
        priority: 7030,
        switch: Switch::OnDemand("packet errors", Toggle::Auto),
        dims: &[
            dim("SctpOutOfBlues")
                .named("invalid")
                .incremental(|s| s.out_of_blues.into()),
            dim("SctpChecksumErrors")
                .named("checksum")
                .incremental(|s| s.checksum_errors.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "sctp",
        id: "fragmentation",
        family: "fragmentation",
        title: "SCTP Fragmentation",
        units: "packets/s",
        priority: 7040,
        switch: Switch::OnDemand("fragmentation", Toggle::Auto),
        dims: &[
            dim("SctpReasmUsrMsgs")
                .named("reassembled")
                .incremental(|s| s.reasm_usr_msgs.into()),
            dim("SctpFragUsrMsgs")
                .named("fragmented")
                .scale(-1, 1)
                .incremental(|s| s.frag_usr_msgs.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "sctp",
        id: "chunks",
        family: "chunks",
        title: "SCTP Chunk Types",
        units: "chunks/s",
        priority: 7050,
        switch: Switch::OnDemand("chunk types", Toggle::Auto),
        dims: &[
            dim("SctpInCtrlChunks")
                .named("InCtrl")
                .incremental(|s| s.in_ctrl_chunks.into()),
            dim("SctpInOrderChunks")
                .named("InOrder")
                .incremental(|s| s.in_order_chunks.into()),
            dim("SctpInUnorderChunks")
                .named("InUnorder")
                .incremental(|s| s.in_unorder_chunks.into()),
            dim("SctpOutCtrlChunks")
                .named("OutCtrl")
                .scale(-1, 1)
                .incremental(|s| s.out_ctrl_chunks.into()),
            dim("SctpOutOrderChunks")
                .named("OutOrder")
                .scale(-1, 1)
                .incremental(|s| s.out_order_chunks.into()),
            dim("SctpOutUnorderChunks")
                .named("OutUnorder")
                .scale(-1, 1)
                .incremental(|s| s.out_unorder_chunks.into()),
        ],
        ..ChartDef::LINE
    },
];

struct SctpSnmp {
    file: KeptFile,
    keys: Keys<Sctp>,
    sample: Sctp,
    charts: Charts<Sctp>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let charts = env.table(&CHARTS).charts(Instance::default());
    Ok(Box::new(SctpSnmp {
        file: KeptFile::open(env.path("filename to monitor", "/proc/net/sctp/snmp"))?,
        keys: Keys::new(KEYS),
        sample: Sctp::default(),
        charts,
    }))
}

impl Module for SctpSnmp {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        const WORDS: Separators = Separators::new(":");
        let text = self.file.read()?;
        self.keys.read_lines(&mut self.sample, text, &WORDS);
        self.charts.update(cx, &self.sample);
        Ok(())
    }
}
