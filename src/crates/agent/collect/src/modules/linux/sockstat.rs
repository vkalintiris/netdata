// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/sockstat`.

use nd_base::ChartType;
use nix::unistd::{SysconfVar, sysconf};

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Dim, Env, Every, Factor, Failure, Instance, KeptFile, Key, Keys, Module,
    ModuleDef, Separators, Start, Switch, Toggle, dim, number, read_once,
};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/sockstat", "sockstat", Start::Module(start));

const WORDS: Separators = Separators::new(":");

#[derive(Default)]
struct Sockets {
    used: u64,
    tcp_in_use: u64,
    tcp_orphan: u64,
    tcp_time_wait: u64,
    tcp_allocated: u64,
    tcp_pages: u64,
    udp_in_use: u64,
    udp_pages: u64,
    udp_lite_in_use: u64,
    /// The file lists UDP-Lite; Linux 7.1 removed it.
    udp_lite_listed: bool,
    raw_in_use: u64,
    frag_in_use: u64,
    frag_bytes: u64,
    page_size: i32,
}

const SOCKETS: &[Key<Sockets>] = &[("used", |s, v| s.used = v)];
const TCP: &[Key<Sockets>] = &[
    ("inuse", |s, v| s.tcp_in_use = v),
    ("orphan", |s, v| s.tcp_orphan = v),
    ("tw", |s, v| s.tcp_time_wait = v),
    ("alloc", |s, v| s.tcp_allocated = v),
    ("mem", |s, v| s.tcp_pages = v),
];
const UDP: &[Key<Sockets>] = &[
    ("inuse", |s, v| s.udp_in_use = v),
    ("mem", |s, v| s.udp_pages = v),
];
const UDP_LITE: &[Key<Sockets>] = &[("inuse", |s, v| s.udp_lite_in_use = v)];
const RAW: &[Key<Sockets>] = &[("inuse", |s, v| s.raw_in_use = v)];
const FRAG: &[Key<Sockets>] = &[
    ("inuse", |s, v| s.frag_in_use = v),
    ("memory", |s, v| s.frag_bytes = v),
];

/// Lines of `section: name value name value`, for this file and for that of IPv6.
pub(super) fn read_sections<S>(sections: &mut [(&str, Keys<S>)], into: &mut S, text: &str) {
    for line in text.lines() {
        let mut words = WORDS.words(line);
        let Some(section) = words.next() else {
            continue;
        };
        let Some((_, keys)) = sections.iter_mut().find(|(name, _)| *name == section) else {
            continue;
        };
        let pairs = std::iter::from_fn(|| Some((words.next()?, words.next()?)));
        keys.read(into, pairs);
    }
}

#[allow(clippy::too_many_arguments)]
const fn chart(
    type_id: &'static str,
    id: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    option: &'static str,
    dims: &'static [Dim<Sockets>],
) -> ChartDef<Sockets> {
    ChartDef {
        type_id,
        id,
        family,
        title,
        units,
        priority,
        switch: Switch::OnDemand(option, Toggle::Auto),
        dims,
        ..ChartDef::LINE
    }
}

/// Pages, shown in KiB.
const fn pages(get: fn(&Sockets) -> crate::Value) -> Dim<Sockets> {
    Dim {
        multiplier: Factor::Of(|s| s.page_size),
        ..dim("mem").scale(1, 1024).absolute(get)
    }
}

static CHARTS: [ChartDef<Sockets>; 9] = [
    chart(
        "ip",
        "sockstat_sockets",
        "sockets",
        "Sockets used for all address families",
        "sockets",
        4310,
        "ipv4 sockets",
        &[dim("used").absolute(|s| s.used.into())],
    ),
    chart(
        "ipv4",
        "sockstat_tcp_sockets",
        "tcp",
        "TCP Sockets",
        "sockets",
        5180,
        "ipv4 TCP sockets",
        &[
            dim("alloc").absolute(|s| s.tcp_allocated.into()),
            dim("orphan").absolute(|s| s.tcp_orphan.into()),
            dim("inuse").absolute(|s| s.tcp_in_use.into()),
            dim("timewait").absolute(|s| s.tcp_time_wait.into()),
        ],
    ),
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "ipv4",
            "sockstat_tcp_mem",
            "tcp",
            "TCP Sockets Memory",
            "KiB",
            5185,
            "ipv4 TCP memory",
            &[pages(|s| s.tcp_pages.into())],
        )
    },
    chart(
        "ipv4",
        "sockstat_udp_sockets",
        "udp",
        "IPv4 UDP Sockets",
        "sockets",
        5260,
        "ipv4 UDP sockets",
        &[dim("inuse").absolute(|s| s.udp_in_use.into())],
    ),
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "ipv4",
            "sockstat_udp_mem",
            "udp",
            "IPv4 UDP Sockets Memory",
            "KiB",
            5265,
            "ipv4 UDP memory",
            &[pages(|s| s.udp_pages.into())],
        )
    },
    ChartDef {
        when: Some(|s| s.udp_lite_listed),
        ..chart(
            "ipv4",
            "sockstat_udplite_sockets",
            "udplite",
            "IPv4 UDPLITE Sockets",
            "sockets",
            5310,
            "ipv4 UDPLITE sockets",
            &[dim("inuse").absolute(|s| s.udp_lite_in_use.into())],
        )
    },
    chart(
        "ipv4",
        "sockstat_raw_sockets",
        "raw",
        "IPv4 RAW Sockets",
        "sockets",
        5450,
        "ipv4 RAW sockets",
        &[dim("inuse").absolute(|s| s.raw_in_use.into())],
    ),
    chart(
        "ipv4",
        "sockstat_frag_sockets",
        "fragments",
        "IPv4 FRAG Sockets",
        "fragments",
        5410,
        "ipv4 FRAG sockets",
        &[dim("inuse").absolute(|s| s.frag_in_use.into())],
    ),
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "ipv4",
            "sockstat_frag_mem",
            "fragments",
            "IPv4 FRAG Sockets Memory",
            "KiB",
            5415,
            "ipv4 FRAG memory",
            &[dim("mem").scale(1, 1024).absolute(|s| s.frag_bytes.into())],
        )
    },
];

/// The limits of TCP, which alerts read. They change seldom.
struct Limits {
    every: Every,
    tcp_mem: std::path::PathBuf,
    max_orphans: std::path::PathBuf,
}

impl Limits {
    fn read(&self, cx: &Cx<'_>, page_size: i32) {
        if let Ok(text) = read_once(&self.max_orphans) {
            let orphans = number(text.trim());
            cx.sink.host_variable("tcp_max_orphans", orphans as f64);
        }
        if let Ok(text) = read_once(&self.tcp_mem) {
            let mut pages = text.split_whitespace().map(number);
            for name in ["tcp_mem_low", "tcp_mem_pressure", "tcp_mem_high"] {
                let kib = pages.next().unwrap_or(0) as f64 * f64::from(page_size) / 1024.0;
                cx.sink.host_variable(name, kib);
            }
        }
    }
}

struct Sockstat {
    file: KeptFile,
    sections: [(&'static str, Keys<Sockets>); 6],
    sockets: Sockets,
    charts: Charts<Sockets>,
    limits: Limits,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let charts = env.table(&CHARTS).charts(Instance::default());
    let every = env.options().seconds("update constants every", 60);
    let page_size = sysconf(SysconfVar::PAGE_SIZE)
        .ok()
        .flatten()
        .and_then(|size| i32::try_from(size).ok())
        .unwrap_or(4096);
    Ok(Box::new(Sockstat {
        limits: Limits {
            every: Every::new(u32::try_from(every.max(0)).unwrap_or(u32::MAX)),
            tcp_mem: env.host_path("/proc/sys/net/ipv4/tcp_mem"),
            max_orphans: env.host_path("/proc/sys/net/ipv4/tcp_max_orphans"),
        },
        file: KeptFile::open(env.path("filename to monitor", "/proc/net/sockstat"))?,
        sections: [
            ("sockets", Keys::new(SOCKETS)),
            ("TCP", Keys::new(TCP)),
            ("UDP", Keys::new(UDP)),
            ("UDPLITE", Keys::new(UDP_LITE)),
            ("RAW", Keys::new(RAW)),
            ("FRAG", Keys::new(FRAG)),
        ],
        sockets: Sockets {
            page_size,
            ..Sockets::default()
        },
        charts,
    }))
}

impl Module for Sockstat {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        if self.limits.every.due(&cx.tick) {
            self.limits.read(cx, self.sockets.page_size);
        }
        let text = self.file.read()?;
        self.sockets.udp_lite_listed = text.contains("UDPLITE:");
        read_sections(&mut self.sections, &mut self.sockets, text);
        self.charts.update(cx, &self.sockets);
        Ok(())
    }
}
