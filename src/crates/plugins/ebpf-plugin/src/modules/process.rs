// SPDX-License-Identifier: GPL-3.0-or-later
//! Processes and threads that begin and end. The programs run where the kernel wakes a new task for the first time, where a task ends
//! (tracepoint `sched_process_exit`) and where the kernel forgets it (`release_task`); a task that ended and is not forgotten is a zombie.
//!
//! A process that starts another program (`exec`) counts as started once more, so a command in a shell makes two starts and one end. They
//! are counted under the process that starts them, not under the new one.
//!
//! How many tasks the kernel forgot is right for the host only: under a process the programs begin again at 0 with each new child, so the
//! charts of applications and cgroups show few of them.

use nd_plugin::{ChartDef, ChartType, Dim, Env, Failure, Module, dim};

use super::counted::{Counted, Host};
use crate::{
    Shared, core,
    owners::Defs,
    process_rows::{Field, Layout},
    programs::{ProcessMaps, Subject},
};

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    PROCESS.start(env, "process")
}

// The totals of the host, in the order of the map.
const EXITS: usize = 0;
const RELEASES: usize = 1;
const FORKS: usize = 2;
const FORK_ERRORS: usize = 3;
const CLONES: usize = 4;
const CLONE_ERRORS: usize = 5;

/// The counters of a process: ends, releases, processes begun, threads begun, errors.
static PROCESS: Counted<6, 16, 5> = Counted {
    subject: Subject {
        legacy: "process",
        legacy_extras: &[],
        core: "process",
        points: &core::process,
        processes: Some(ProcessMaps {
            rows: "tbl_pid_stats",
            control: "process_ctrl",
        }),
    },
    totals: "tbl_total_stats",
    layout: Layout {
        name: 4,
        counters: [
            Field::Word(10),
            Field::Word(11),
            Field::Word(12),
            Field::Word(13),
            Field::Word(14),
        ],
    },
    host: &[
        ChartDef {
            id: "process_thread",
            context: "system.process_thread",
            title: "Start process",
            priority: 21002,
            dims: &[
                dim("_do_fork")
                    .named("process")
                    .incremental(|s| s.now[FORKS].into()),
                dim("sys_clone")
                    .named("thread")
                    .incremental(|s| s.now[CLONES].into()),
            ],
            ..HOST
        },
        ChartDef {
            id: "exit",
            context: "system.exit",
            title: "Exit process",
            priority: 21003,
            dims: &[
                dim("do_exit")
                    .named("process")
                    .incremental(|s| s.now[EXITS].into()),
                dim("release_task")
                    .named("task")
                    .incremental(|s| s.now[RELEASES].into()),
            ],
            ..HOST
        },
        ChartDef {
            id: "process_status",
            context: "system.process_status",
            title: "Process not closed",
            units: "calls",
            priority: 21004,
            dims: &[
                dim("process").absolute(|s| (s.grown(FORKS) - s.grown(CLONES)).into()),
                dim("zombie").absolute(|s| (s.grown(EXITS) - s.grown(RELEASES)).into()),
            ],
            ..HOST
        },
    ],
    host_errors: &[ChartDef {
        id: "task_error",
        context: "system.task_error",
        title: "Fails to create process",
        priority: 21005,
        dims: &[
            dim("_do_fork")
                .named("process")
                .incremental(|s| s.now[FORK_ERRORS].into()),
            dim("sys_clone")
                .named("thread")
                .incremental(|s| s.now[CLONE_ERRORS].into()),
        ],
        ..HOST
    }],
    defs: Defs {
        app: &[
            ChartDef {
                id: "{}_ebpf_process_start",
                context: "app.ebpf_process_start",
                title: "Process started.",
                priority: 20161,
                dims: PROCESSES,
                ..APP
            },
            ChartDef {
                id: "{}_ebpf_thread_start",
                context: "app.ebpf_thread_start",
                title: "Threads started.",
                priority: 20162,
                dims: THREADS,
                ..APP
            },
            ChartDef {
                id: "{}_ebpf_task_exit",
                context: "app.ebpf_task_exit",
                title: "Tasks starts exit process.",
                priority: 20163,
                dims: ENDED,
                ..APP
            },
            ChartDef {
                id: "{}_ebpf_task_released",
                context: "app.ebpf_task_released",
                title: "Tasks released.",
                priority: 20164,
                dims: RELEASED,
                ..APP
            },
        ],
        cgroup: &[
            ChartDef {
                id: "process_create",
                context: "cgroup.process_create",
                title: "Process started",
                priority: 45000,
                dims: &[dim("_do_fork")
                    .named("process")
                    .incremental(|s| s[2].into())],
                ..CGROUP
            },
            ChartDef {
                id: "thread_create",
                context: "cgroup.thread_create",
                title: "Threads started",
                priority: 45001,
                dims: &[dim("sys_clone")
                    .named("thread")
                    .incremental(|s| s[3].into())],
                ..CGROUP
            },
            ChartDef {
                id: "task_exit",
                context: "cgroup.task_exit",
                title: "Tasks starts exit process.",
                priority: 45002,
                dims: &[dim("do_exit").named("process").incremental(|s| s[0].into())],
                ..CGROUP
            },
            ChartDef {
                id: "task_close",
                context: "cgroup.task_close",
                title: "Tasks closed",
                priority: 45003,
                dims: &[dim("release_task")
                    .named("task")
                    .incremental(|s| s[1].into())],
                ..CGROUP
            },
        ],
        service: &[
            ChartDef {
                id: "process_create",
                context: "systemd.service.process_create",
                title: "Process started",
                priority: 20065,
                dims: PROCESSES,
                ..SERVICE
            },
            ChartDef {
                id: "thread_create",
                context: "systemd.service.thread_create",
                title: "Threads started",
                priority: 20066,
                dims: THREADS,
                ..SERVICE
            },
            ChartDef {
                id: "task_exit",
                context: "systemd.service.task_exit",
                title: "Tasks starts exit process.",
                priority: 20067,
                dims: ENDED,
                ..SERVICE
            },
            ChartDef {
                id: "task_close",
                context: "systemd.service.task_close",
                title: "Tasks closed",
                priority: 20068,
                dims: RELEASED,
                ..SERVICE
            },
        ],
    },
    defs_errors: Defs {
        app: &[ChartDef {
            id: "{}_ebpf_task_error",
            context: "app.ebpf_task_error",
            priority: 20165,
            title: "Errors to create process or threads.",
            dims: ERRORS,
            ..APP
        }],
        cgroup: &[ChartDef {
            id: "task_error",
            context: "cgroup.task_error",
            priority: 45004,
            title: "Errors to create process or threads.",
            dims: &[dim("do_exit").named("process").incremental(|s| s[4].into())],
            ..CGROUP
        }],
        service: &[ChartDef {
            id: "task_error",
            context: "systemd.service.task_error",
            priority: 20069,
            title: "Errors to create process or threads.",
            dims: ERRORS,
            ..SERVICE
        }],
    },
};

const HOST: ChartDef<Host<6>> = ChartDef {
    type_id: "system",
    family: "processes",
    units: "calls/s",
    ..ChartDef::LINE
};

const APP: ChartDef<[u64; 5]> = ChartDef {
    type_id: "app",
    family: "processes",
    units: "calls/s",
    ..ChartDef::STACKED
};

const CGROUP: ChartDef<[u64; 5]> = ChartDef {
    type_id: "{}",
    kind: ChartType::Line,
    ..APP
};

const SERVICE: ChartDef<[u64; 5]> = ChartDef {
    type_id: "{}",
    family: "process",
    ..APP
};

const ENDED: &[Dim<[u64; 5]>] = &[dim("calls").incremental(|s| s[0].into())];
const RELEASED: &[Dim<[u64; 5]>] = &[dim("calls").incremental(|s| s[1].into())];
const PROCESSES: &[Dim<[u64; 5]>] = &[dim("calls").incremental(|s| s[2].into())];
const THREADS: &[Dim<[u64; 5]>] = &[dim("calls").incremental(|s| s[3].into())];
const ERRORS: &[Dim<[u64; 5]>] = &[dim("calls").incremental(|s| s[4].into())];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Settings,
        modules::counted::fixture::Numbers,
        test_host::{TestHost, settings},
    };

    #[test]
    fn begun_ended_and_not_closed() {
        let host = TestHost::new("process", settings(), "");
        let numbers = Numbers::new();
        let mut rig =
            host.rig(|env| PROCESS.with_source(env, "process", Box::new(numbers.clone())));
        numbers.set_totals([100, 90, 200, 1, 50, 2]);
        rig.collect().unwrap();
        let value = |rig: &nd_plugin::Rig, chart: &str, dimension: &str| {
            let chart = rig.recorder.chart(chart).unwrap();
            chart.value(dimension)
        };
        assert_eq!(value(&rig, "system.process_thread", "sys_clone"), Some(50));
        // nobody knows what happened before
        assert_eq!(value(&rig, "system.process_status", "zombie"), Some(0));

        numbers.set_totals([107, 92, 210, 1, 54, 2]);
        rig.after(10).unwrap();
        assert_eq!(value(&rig, "system.process_thread", "_do_fork"), Some(210));
        assert_eq!(value(&rig, "system.process_status", "zombie"), Some(5));
        assert_eq!(value(&rig, "system.process_status", "process"), Some(6));
        assert!(rig.recorder.chart("system.task_error").is_none());
    }

    #[test]
    fn errors_only_when_they_are_counted() {
        let settings = Settings {
            errors: true,
            cgroups: false,
            ..settings()
        };
        let host = TestHost::new("process", settings, "");
        host.begin(10, "sh");
        let numbers = Numbers::new();
        numbers.set_totals([0, 0, 0, 4, 0, 5]);
        numbers.set_row(10, "sh", [0, 0, 0, 0, 6]);
        let mut rig =
            host.rig(|env| PROCESS.with_source(env, "process", Box::new(numbers.clone())));
        rig.collect().unwrap();
        let chart = |id: &str| rig.recorder.chart(id).unwrap();
        assert_eq!(chart("system.task_error").value("sys_clone"), Some(5));
        assert_eq!(chart("app.other_ebpf_task_error").value("calls"), Some(6));
    }
}
