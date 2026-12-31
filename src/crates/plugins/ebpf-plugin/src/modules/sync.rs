// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls of the system calls that write data from memory to disk: `sync`, `syncfs`, `msync`, `fsync`, `fdatasync` and `sync_file_range`,
//! for the whole host. A program runs where the kernel enters each of these system calls.

use nd_plugin::{ChartDef, Charts, Cx, Env, Failure, Instance, Module, Value, dim};

use crate::{
    Shared, core,
    programs::{Method, Opened, Subject},
};

/// A system call that is counted by programs of its own.
#[derive(Clone, Copy)]
struct Call {
    /// Also the name of its legacy file and of its option in `[syscalls]` of `ebpf.d/sync.conf`.
    name: &'static str,
    /// The map of the legacy file.
    legacy_map: &'static str,
}

// The places of the calls in `CALLS`.
const SYNC: usize = 0;
const SYNCFS: usize = 1;
const MSYNC: usize = 2;
const FSYNC: usize = 3;
const FDATASYNC: usize = 4;
const SYNC_FILE_RANGE: usize = 5;

const CALLS: [Call; 6] = [
    Call {
        name: "sync",
        legacy_map: "tbl_sync",
    },
    Call {
        name: "syncfs",
        legacy_map: "tbl_syncfs",
    },
    Call {
        name: "msync",
        legacy_map: "tbl_msync",
    },
    Call {
        name: "fsync",
        legacy_map: "tbl_fsync",
    },
    Call {
        name: "fdatasync",
        legacy_map: "tbl_fdatasync",
    },
    Call {
        name: "sync_file_range",
        legacy_map: "tbl_syncfr",
    },
];

/// The one CO-RE file serves every call, and names its map so.
const CORE_MAP: &str = "tbl_sync";

/// The calls since the programs were loaded, in the order of `CALLS`. None for a call that is not counted.
type Totals = [Option<u64>; 6];

// A chart of two calls is drawn with one of them when the other is not counted.
static CHARTS: [ChartDef<Totals>; 4] = [
    ChartDef {
        id: "file_sync",
        context: "mem.file_sync",
        title: "Monitor calls to fsync(2) and fdatasync(2).",
        priority: 21300,
        dims: &[
            dim("fsync").incremental(|totals: &Totals| Value::or_absent(totals[FSYNC])),
            dim("fdatasync").incremental(|totals: &Totals| Value::or_absent(totals[FDATASYNC])),
        ],
        ..CHART
    },
    ChartDef {
        id: "memory_map",
        context: "mem.memory_map",
        title: "Monitor calls to msync(2).",
        priority: 21301,
        dims: &[dim("msync").incremental(|totals: &Totals| Value::or_absent(totals[MSYNC]))],
        ..CHART
    },
    ChartDef {
        id: "sync",
        context: "mem.sync",
        title: "Monitor calls to sync(2) and syncfs(2).",
        priority: 21302,
        dims: &[
            dim("sync").incremental(|totals: &Totals| Value::or_absent(totals[SYNC])),
            dim("syncfs").incremental(|totals: &Totals| Value::or_absent(totals[SYNCFS])),
        ],
        ..CHART
    },
    ChartDef {
        id: "file_segment",
        context: "mem.file_segment",
        title: "Monitor calls to sync_file_range(2).",
        priority: 21303,
        dims: &[dim("sync_file_range")
            .incremental(|totals: &Totals| Value::or_absent(totals[SYNC_FILE_RANGE]))],
        ..CHART
    },
];

const CHART: ChartDef<Totals> = ChartDef {
    type_id: "mem",
    family: "synchronization (eBPF)",
    units: "calls/s",
    ..ChartDef::LINE
};

/// Where the number of one call comes from: the kernel, or a test.
trait Source {
    fn total(&mut self) -> Result<u64, Failure>;
}

struct Kernel {
    opened: Opened,
    map: &'static str,
}

impl Source for Kernel {
    fn total(&mut self) -> Result<u64, Failure> {
        // the map has one counter: the calls
        let [calls] = self.opened.totals(self.map)?;
        Ok(calls)
    }
}

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    with_opener(env, |call| open(env, call))
}

/// Loads the programs of one call.
fn open(env: &Env<Shared>, call: Call) -> Result<Box<dyn Source>, Failure> {
    let points = move |way| core::sync(call.name, way);
    let subject = Subject {
        legacy: call.name,
        legacy_extras: &[],
        core: "sync",
        points: &points,
        processes: None,
    };
    let opened = env.shared().open("sync", &subject)?;
    let map = match opened.method {
        Method::Core(_) => CORE_MAP,
        Method::Legacy => call.legacy_map,
    };
    Ok(Box::new(Kernel { opened, map }))
}

/// Makes the module from the calls that are switched on and that `open` can count.
fn with_opener(
    env: &Env<Shared>,
    mut open: impl FnMut(Call) -> Result<Box<dyn Source>, Failure>,
) -> Result<Box<dyn Module>, Failure> {
    let settings = &env.shared().module("sync")?.settings;
    let mut refused = Vec::new();
    let sources = CALLS.map(|call| {
        if !settings.own.get_bool("syscalls", call.name, true) {
            return None;
        }
        // a first reading tells that the map is there
        let source = open(call).and_then(|mut source| source.total().map(|_| source));
        source
            .map_err(|why| refused.push((call.name, why.to_string())))
            .ok()
    });
    if sources.iter().all(Option::is_none) {
        let reasons: Vec<String> = refused
            .iter()
            .map(|(call, why)| format!("{call}: {why}"))
            .collect();
        return Err(Failure::disable(if reasons.is_empty() {
            "all system calls are switched off in [syscalls] of ebpf.d/sync.conf".to_string()
        } else {
            reasons.join("; ")
        }));
    }
    for (call, why) in refused {
        tracing::warn!("sync: the calls of {call} are not counted: {why}");
    }
    Ok(Box::new(Sync {
        every: settings.every,
        sources,
        charts: env.table(&CHARTS).charts(Instance::default()),
    }))
}

struct Sync {
    every: u32,
    sources: [Option<Box<dyn Source>>; 6],
    charts: Charts<Totals>,
}

impl Module for Sync {
    fn every(&self) -> u32 {
        self.every
    }

    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut totals: Totals = [None; 6];
        for (total, source) in totals.iter_mut().zip(&mut self.sources) {
            if let Some(source) = source {
                *total = Some(source.total()?);
            }
        }
        self.charts.update(cx, &totals);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use nd_plugin::Rig;

    use super::*;
    use crate::{
        config::Settings,
        test_host::{TestHost, settings},
    };

    type Numbers = Rc<[Cell<u64>; 6]>;

    struct Fixture(Numbers, usize);

    impl Source for Fixture {
        fn total(&mut self) -> Result<u64, Failure> {
            Ok(self.0[self.1].get())
        }
    }

    fn numbers(totals: [u64; 6]) -> Numbers {
        Rc::new(totals.map(Cell::new))
    }

    /// The kernel takes no programs for the calls in `missing`.
    fn rig(settings: Settings, numbers: &Numbers, missing: &[&str]) -> Rig {
        let host = TestHost::new("sync", settings, "");
        host.rig(|env| {
            with_opener(env, |call| {
                if missing.contains(&call.name) {
                    return Err(Failure::disable("no such function"));
                }
                let at = CALLS.iter().position(|c| c.name == call.name).unwrap();
                Ok(Box::new(Fixture(numbers.clone(), at)))
            })
        })
    }

    fn switched_off(calls: &[&str]) -> Settings {
        let settings = settings();
        for call in calls {
            settings.own.set("syscalls", call, "no");
        }
        settings
    }

    /// The id, priority, title and dimensions of a chart.
    type Expected = (
        &'static str,
        i32,
        &'static str,
        &'static [(&'static str, i64)],
    );

    #[test]
    fn every_call_in_its_chart() {
        let numbers = numbers([1, 2, 3, 4, 5, 6]);
        let mut rig = rig(settings(), &numbers, &[]);
        rig.collect().unwrap();
        let expected: [Expected; 4] = [
            (
                "mem.file_sync",
                21300,
                "Monitor calls to fsync(2) and fdatasync(2).",
                &[("fsync", 4), ("fdatasync", 5)],
            ),
            (
                "mem.memory_map",
                21301,
                "Monitor calls to msync(2).",
                &[("msync", 3)],
            ),
            (
                "mem.sync",
                21302,
                "Monitor calls to sync(2) and syncfs(2).",
                &[("sync", 1), ("syncfs", 2)],
            ),
            (
                "mem.file_segment",
                21303,
                "Monitor calls to sync_file_range(2).",
                &[("sync_file_range", 6)],
            ),
        ];
        for (id, priority, title, dims) in expected {
            let chart = rig.recorder.chart(id).unwrap();
            assert_eq!(chart.context, id);
            assert_eq!((chart.priority, chart.title.as_str()), (priority, title));
            assert_eq!(chart.family, "synchronization (eBPF)");
            assert_eq!(chart.units, "calls/s");
            let found: Vec<_> = chart
                .dimensions
                .iter()
                .map(|d| (d.id.as_str(), d.value.unwrap()))
                .collect();
            assert_eq!(found, dims, "{id}");
        }

        numbers[SYNC].set(9);
        rig.after(10).unwrap();
        let sync = rig.recorder.chart("mem.sync").unwrap();
        assert_eq!(sync.value("sync"), Some(9));
    }

    #[test]
    fn the_others_go_on() {
        let numbers = numbers([1, 2, 3, 4, 5, 6]);
        let mut rig = rig(
            switched_off(&["msync", "syncfs"]),
            &numbers,
            &["fsync", "sync_file_range"],
        );
        rig.collect().unwrap();
        assert_eq!(rig.recorder.live(), ["mem.file_sync", "mem.sync"]);
        let dims = |id| rig.recorder.chart(id).unwrap().dimensions.len();
        assert_eq!((dims("mem.file_sync"), dims("mem.sync")), (1, 1));
    }

    #[test]
    fn nothing_to_count() {
        let all: Vec<&str> = CALLS.iter().map(|call| call.name).collect();
        for (off, reason) in [
            (&all[..], "switched off"),
            (&[][..], "sync_file_range: no such function"),
        ] {
            let host = TestHost::new("sync", switched_off(off), "");
            host.rig(|env| {
                let failed = with_opener(env, |call| {
                    assert!(!off.contains(&call.name));
                    Err(Failure::disable("no such function"))
                });
                let why = failed.err().unwrap();
                assert!(matches!(why, Failure::Disable(_)));
                assert!(why.to_string().contains(reason), "{why}");
                Ok(Box::new(Idle))
            });
        }
    }

    /// What the rig runs when the test is about a module that does not start.
    struct Idle;

    impl Module for Idle {
        fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
            Ok(())
        }
    }
}
