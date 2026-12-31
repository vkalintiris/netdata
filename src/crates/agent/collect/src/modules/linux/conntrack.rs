// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection tracker: `/proc/net/stat/nf_conntrack`, with a line of hexadecimal counters for each CPU, or only the
//! number of connections when that file is not there.

use std::path::PathBuf;

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, Env, Every, Failure, Instance, KeptFile, Module, ModuleDef, Separators,
    Start, Switch, Toggle, Value, dim, hex, number, read_once,
};

const SECTION: &str = "plugin:proc:/proc/net/stat/nf_conntrack";
const MAX_SECTION: &str = "plugin:proc:/proc/sys/net/netfilter/nf_conntrack_max";
const COUNT_SECTION: &str = "plugin:proc:/proc/sys/net/netfilter/nf_conntrack_count";
const CONNECTIONS: &str = "netfilter connections";
/// The columns that are charted, as the head of the file names them. A dimension takes its value from the place here.
const COLUMNS: [&str; 17] = [
    "entries",
    "searched",
    "found",
    "new",
    "invalid",
    "ignore",
    "delete",
    "delete_list",
    "insert",
    "insert_failed",
    "drop",
    "early_drop",
    "icmp_error",
    "expect_new",
    "expect_create",
    "expect_delete",
    "search_restart",
];

pub(super) const MODULE: ModuleDef = ModuleDef {
    module: "/proc/net/stat/nf_conntrack",
    own_section: SECTION,
    ..proc_module(
        "/proc/net/stat/conntrack",
        "conntrack",
        Start::Module(start),
    )
};

#[derive(Default)]
struct Tracked {
    entries: u64,
    /// The sums over the CPUs. None for a column that the head does not name: Linux 5.10 has `clashres` where `searched`
    /// was, 5.15 `chainlength` where `delete_list` was.
    sums: [Option<u64>; COLUMNS.len()],
}

impl Tracked {
    fn parse(text: &str) -> Self {
        const WORDS: Separators = Separators::new(":");
        let mut tracked = Self::default();
        let mut lines = text.lines();
        let head = lines.next().unwrap_or_default();
        // where each column of a line goes
        let places: Vec<Option<usize>> = WORDS
            .words(head)
            .map(|name| COLUMNS.iter().position(|known| *known == name))
            .collect();
        for line in lines {
            let count = WORDS.words(line).count();
            if count < places.len() {
                if count != 0 {
                    tracing::error!("a line of nf_conntrack has fewer columns than its head");
                }
                continue;
            }
            for (place, word) in places.iter().zip(WORDS.words(line)) {
                let Some(place) = *place else { continue };
                let value = hex(word);
                // every CPU says how many there are
                if place == 0 {
                    if tracked.entries == 0 {
                        tracked.entries = value;
                    }
                } else if let Some(sum) = tracked.sums.get_mut(place) {
                    *sum = Some(sum.unwrap_or(0).wrapping_add(value));
                }
            }
        }
        tracked
    }

    fn sum(&self, place: usize) -> Value {
        Value::or_absent(self.sums.get(place).copied().flatten())
    }

    /// For the counters that some kernels print as a constant zero under their old name: `searched`, `new`, `delete` and
    /// `delete_list` since 4.9, `ignore` since 5.10. Without any count there is no dimension.
    fn counted(&self, place: usize) -> Value {
        let sum = self.sums.get(place).copied().flatten();
        Value::or_absent(sum.filter(|sum| *sum != 0))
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
            dim("new").incremental(|t| t.counted(3)),
            dim("ignore").scale(-1, 1).incremental(|t| t.counted(5)),
            dim("invalid").scale(-1, 1).incremental(|t| t.sum(4)),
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
            dim("inserted").incremental(|t| t.sum(8)),
            dim("deleted").scale(-1, 1).incremental(|t| t.counted(6)),
            dim("delete_list")
                .scale(-1, 1)
                .incremental(|t| t.counted(7)),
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
            dim("created").incremental(|t| t.sum(14)),
            dim("deleted").scale(-1, 1).incremental(|t| t.sum(15)),
            dim("new").incremental(|t| t.sum(13)),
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
            dim("searched").incremental(|t| t.counted(1)),
            dim("restarted").scale(-1, 1).incremental(|t| t.sum(16)),
            dim("found").incremental(|t| t.sum(2)),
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
            dim("icmp_error").incremental(|t| t.sum(12)),
            dim("insert_failed").scale(-1, 1).incremental(|t| t.sum(9)),
            dim("drop").scale(-1, 1).incremental(|t| t.sum(10)),
            dim("early_drop").scale(-1, 1).incremental(|t| t.sum(11)),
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::Rig;

    /// The columns of the head are those of the file of the kernel.
    fn sample(head: &str, line: &str) -> Vec<String> {
        let host = tempfile::tempdir().unwrap();
        let stat = host.path().join("proc/net/stat");
        fs::create_dir_all(&stat).unwrap();
        fs::write(
            stat.join("nf_conntrack"),
            format!("{head}\n{line}\n{line}\n"),
        )
        .unwrap();
        let mut rig = Rig::start(&MODULE, host.path(), []).unwrap();
        rig.collect().unwrap();
        let charts = rig.recorder.charts();
        charts
            .iter()
            .flat_map(|(id, chart)| {
                let of = |d: &crate::RecordedDimension| format!("{id}/{}", d.id);
                chart.dimensions.iter().map(of).collect::<Vec<_>>()
            })
            .collect()
    }

    const TAIL: &str = "insert insert_failed drop early_drop icmp_error  expect_new expect_create expect_delete search_restart";

    #[test]
    fn counters_that_the_kernel_no_longer_has_give_nothing() {
        // Linux 3.10
        let old = sample(
            &format!("entries  searched found new invalid ignore delete delete_list {TAIL}"),
            "14  00000002 35c 15 00000001 30c 10 10 15 0 0 0 0  0 0 0 0",
        );
        // Linux 6.1
        let new = sample(
            &format!("entries  clashres found new invalid ignore delete chainlength {TAIL}"),
            "14  00000002 35c 0 00000001 0 0 5 15 0 0 0 0  0 0 0 0",
        );
        let gone = [
            "netfilter.conntrack_new/new",
            "netfilter.conntrack_new/ignore",
            "netfilter.conntrack_changes/deleted",
            "netfilter.conntrack_changes/delete_list",
            "netfilter.conntrack_search/searched",
        ];
        for dimension in gone {
            assert!(old.iter().any(|d| d == dimension), "{dimension}");
            assert!(!new.iter().any(|d| d == dimension), "{dimension}");
        }
        for dimension in [
            "netfilter.conntrack_new/invalid",
            "netfilter.conntrack_search/found",
        ] {
            assert!(new.iter().any(|d| d == dimension), "{dimension}");
        }
    }
}
