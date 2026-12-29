// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection tracker: `/proc/net/stat/nf_conntrack`, with a line of hexadecimal counters for each CPU, or only the
//! number of connections when that file is not there.

use std::path::PathBuf;

use crate::{
    ChartDef, Charts, Cx, Env, Every, Failure, Instance, KeptFile, Module, ModuleDef, Separators,
    Start, Switch, Toggle, dim, hex, number, read_once,
};

const SECTION: &str = "plugin:proc:/proc/net/stat/nf_conntrack";
const MAX_SECTION: &str = "plugin:proc:/proc/sys/net/netfilter/nf_conntrack_max";
const COUNT_SECTION: &str = "plugin:proc:/proc/sys/net/netfilter/nf_conntrack_count";
const CONNECTIONS: &str = "netfilter connections";
const COLUMNS: usize = 17;

pub(super) const MODULE: ModuleDef = ModuleDef {
    module: "/proc/net/stat/nf_conntrack",
    own_section: SECTION,
    ..ModuleDef::proc(
        "/proc/net/stat/conntrack",
        "conntrack",
        Start::Module(start),
    )
};

#[derive(Default)]
struct Tracked {
    entries: u64,
    /// The sums of the columns over the CPUs. From column 1: searched, found, new, invalid, ignore, delete, delete_list,
    /// insert, insert_failed, drop, early_drop, icmp_error, expect_new, expect_create, expect_delete, search_restart.
    sums: [u64; COLUMNS],
}

impl Tracked {
    fn parse(text: &str) -> Self {
        const WORDS: Separators = Separators::new(":");
        let mut tracked = Self::default();
        for line in text.lines().skip(1) {
            let Some(columns) = WORDS.first::<COLUMNS>(line) else {
                if !line.trim().is_empty() {
                    tracing::error!("a line of nf_conntrack has less than {COLUMNS} columns");
                }
                continue;
            };
            let columns = columns.map(hex);
            // every CPU says how many there are
            if tracked.entries == 0 {
                tracked.entries = columns[0];
            }
            for (sum, value) in tracked.sums.iter_mut().zip(columns) {
                *sum = sum.wrapping_add(value);
            }
        }
        tracked
    }
}

static CHARTS: [ChartDef<Tracked>; 6] = [
    ChartDef {
        type_id: "netfilter",
        id: "conntrack_sockets",
        family: "conntrack",
        title: "Connection Tracker Connections",
        units: "active connections",
        priority: 8700,
        switch: Switch::YesNo(CONNECTIONS, true),
        dims: &[dim("connections").absolute(|t| t.entries.into())],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netfilter",
        id: "conntrack_new",
        family: "conntrack",
        title: "Connection Tracker New Connections",
        units: "connections/s",
        priority: 8701,
        switch: Switch::YesNo("netfilter new connections", true),
        dims: &[
            dim("new").incremental(|t| t.sums[3].into()),
            dim("ignore").scale(-1, 1).incremental(|t| t.sums[5].into()),
            dim("invalid")
                .scale(-1, 1)
                .incremental(|t| t.sums[4].into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netfilter",
        id: "conntrack_changes",
        family: "conntrack",
        title: "Connection Tracker Changes",
        units: "changes/s",
        priority: 8702,
        switch: Switch::YesNo("netfilter connection changes", true),
        dims: &[
            dim("inserted").incremental(|t| t.sums[8].into()),
            dim("deleted")
                .scale(-1, 1)
                .incremental(|t| t.sums[6].into()),
            dim("delete_list")
                .scale(-1, 1)
                .incremental(|t| t.sums[7].into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netfilter",
        id: "conntrack_expect",
        family: "conntrack",
        title: "Connection Tracker Expectations",
        units: "expectations/s",
        priority: 8703,
        switch: Switch::YesNo("netfilter connection expectations", true),
        dims: &[
            dim("created").incremental(|t| t.sums[14].into()),
            dim("deleted")
                .scale(-1, 1)
                .incremental(|t| t.sums[15].into()),
            dim("new").incremental(|t| t.sums[13].into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netfilter",
        id: "conntrack_search",
        family: "conntrack",
        title: "Connection Tracker Searches",
        units: "searches/s",
        priority: 8710,
        switch: Switch::YesNo("netfilter connection searches", true),
        dims: &[
            dim("searched").incremental(|t| t.sums[1].into()),
            dim("restarted")
                .scale(-1, 1)
                .incremental(|t| t.sums[16].into()),
            dim("found").incremental(|t| t.sums[2].into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netfilter",
        id: "conntrack_errors",
        family: "conntrack",
        title: "Connection Tracker Errors",
        units: "events/s",
        priority: 8705,
        switch: Switch::YesNo("netfilter errors", true),
        dims: &[
            dim("icmp_error").incremental(|t| t.sums[12].into()),
            dim("insert_failed")
                .scale(-1, 1)
                .incremental(|t| t.sums[9].into()),
            dim("drop").scale(-1, 1).incremental(|t| t.sums[10].into()),
            dim("early_drop")
                .scale(-1, 1)
                .incremental(|t| t.sums[11].into()),
        ],
        ..ChartDef::LINE
    },
];

/// Where the numbers come from.
enum Source {
    Stat(KeptFile),
    /// The kernel only says how many connections there are.
    Count(PathBuf),
}

struct Conntrack {
    source: Source,
    charts: Charts<Tracked>,
    max: PathBuf,
    max_every: Every,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let of = |own_section| {
        env.setup.env(&ModuleDef {
            own_section,
            ..MODULE
        })
    };
    let stat = env.path("filename to monitor", "/proc/net/stat/nf_conntrack");
    let max = of(MAX_SECTION);
    let max_path = max.path(
        "filename to monitor",
        "/proc/sys/net/netfilter/nf_conntrack_max",
    );
    let max_every = max.options().number("read every seconds", 10);
    let stat = KeptFile::open(stat).ok();
    let full = stat.is_some();
    let (source, has_connections) = match stat {
        Some(file) => (Source::Stat(file), true),
        None => {
            let count = of(COUNT_SECTION).path(
                "filename to monitor",
                "/proc/sys/net/netfilter/nf_conntrack_count",
            );
            let readable = read_once(&count).is_ok();
            (Source::Count(count), readable)
        }
    };
    // without the statistics only the number is there to show
    let default = |name: &str, _| {
        Toggle::from(if name == CONNECTIONS {
            has_connections
        } else {
            full
        })
    };
    let table = env.table_with(&CHARTS, default);
    if !full && !env.options().boolean(CONNECTIONS, has_connections) {
        return Err(Failure::disable("the connection tracker is not there"));
    }
    Ok(Box::new(Conntrack {
        source,
        charts: table.charts(Instance::default()),
        max: max_path,
        max_every: Every::new(u32::try_from(max_every.max(0)).unwrap_or(u32::MAX)),
    }))
}

impl Module for Conntrack {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let tracked = match &mut self.source {
            Source::Stat(file) => Tracked::parse(file.read()?),
            Source::Count(path) => Tracked {
                entries: number(read_once(path)?.trim()),
                ..Tracked::default()
            },
        };
        if self.max_every.due(&cx.tick)
            && let Ok(max) = read_once(&self.max)
        {
            let max = number(max.trim()) as f64;
            cx.sink.host_variable("netfilter_conntrack_max", max);
        }
        self.charts.update(cx, &tracked);
        Ok(())
    }
}
