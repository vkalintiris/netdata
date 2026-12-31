// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls of the four system calls for shared memory of System V: `shmget`, `shmat`, `shmdt` and `shmctl`. The programs run where the kernel
//! enters each of them, and count under the process that calls.
//!
//! In `[syscalls]` of `ebpf.d/shm.conf` a call can be switched off: it then has no charts and no dimension. Its program stays attached.

use nd_config::Config;
use nd_plugin::{ChartDef, ChartType, Dim, Env, Failure, Module, Value, dim};

use super::counted::{Counted, Host};
use crate::{
    Shared, core,
    owners::Defs,
    process_rows::{Field, Layout},
    programs::{ProcessMaps, Subject},
};

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    let own = &env.shared().module("shm")?.settings.own;
    let table = table(own)
        .ok_or_else(|| Failure::disable("all calls are switched off in [syscalls] of shm.conf"))?;
    table.start(env, "shm")
}

/// Counters of the host, words of a row, counters of a process. All are the calls, in the order of [`CALLS`].
type Shm = Counted<4, 14, 4>;

/// `netdata_shm_t` of the programs.
const LAYOUT: Layout<14, 4> = Layout {
    name: 5,
    counters: [
        Field::Word(9),
        Field::Word(10),
        Field::Word(11),
        Field::Word(12),
    ],
};

/// What differs between the charts of the calls.
struct Call {
    /// In `[syscalls]`.
    option: &'static str,
    /// The dimension of the host and of a cgroup.
    dimension: &'static str,
    id: &'static str,
    app_id: &'static str,
    app_context: &'static str,
    cgroup_context: &'static str,
    service_context: &'static str,
    title: &'static str,
}

const CALLS: [Call; 4] = [
    Call {
        option: "shmget",
        dimension: "get",
        id: "shmget_call",
        app_id: "{}_ebpf_shmget_call",
        app_context: "app.ebpf_shmget_call",
        cgroup_context: "cgroup.shmget",
        service_context: "systemd.service.shmget",
        title: "Calls to syscall shmget(2).",
    },
    Call {
        option: "shmat",
        dimension: "at",
        id: "shmat_call",
        app_id: "{}_ebpf_shmat_call",
        app_context: "app.ebpf_shmat_call",
        cgroup_context: "cgroup.shmat",
        service_context: "systemd.service.shmat",
        title: "Calls to syscall shmat(2).",
    },
    Call {
        option: "shmdt",
        dimension: "dt",
        id: "shmdt_call",
        app_id: "{}_ebpf_shmdt_call",
        app_context: "app.ebpf_shmdt_call",
        cgroup_context: "cgroup.shmdt",
        service_context: "systemd.service.shmdt",
        title: "Calls to syscall shmdt(2).",
    },
    Call {
        option: "shmctl",
        dimension: "ctl",
        id: "shmctl_call",
        app_id: "{}_ebpf_shmctl_call",
        app_context: "app.ebpf_shmctl_call",
        cgroup_context: "cgroup.shmctl",
        service_context: "systemd.service.shmctl",
        title: "Calls to syscall shmctl(2).",
    },
];

/// The charts of one call, and its dimension in the chart of the host.
struct CallCharts {
    option: &'static str,
    host: Dim<Host<4>>,
    app: ChartDef<[u64; 4]>,
    cgroup: ChartDef<[u64; 4]>,
    service: ChartDef<[u64; 4]>,
}

/// The counter at place `C`. The place is a constant, because the values of charts are read by plain functions.
fn counter<const C: usize>(counters: &[u64; 4]) -> Value {
    counters.get(C).copied().unwrap_or(0).into()
}

/// `C` is the place of the call in [`CALLS`] and of its counter.
fn charts<const C: usize>(call: &Call) -> CallCharts {
    let place = C as i32;
    let common = |priority| ChartDef {
        family: "ipc shm",
        title: call.title,
        units: "calls/s",
        priority: priority + place,
        ..ChartDef::STACKED
    };
    CallCharts {
        option: call.option,
        host: dim(call.dimension).incremental(|s: &Host<4>| counter::<C>(&s.now)),
        app: ChartDef {
            type_id: "app",
            id: call.app_id,
            context: call.app_context,
            dims: const { &[dim("calls").incremental(counter::<C>)] },
            ..common(20191)
        },
        cgroup: ChartDef {
            type_id: "{}",
            id: call.id,
            context: call.cgroup_context,
            kind: ChartType::Line,
            dims: vec![dim(call.dimension).incremental(counter::<C>)].leak(),
            ..common(45800)
        },
        service: ChartDef {
            type_id: "{}",
            id: call.id,
            context: call.service_context,
            dims: const { &[dim("calls").incremental(counter::<C>)] },
            ..common(20191)
        },
    }
}

/// The table with the charts of the calls that are on; none when all are off. Which they are is known only now, so the table is made here
/// and kept as long as the program runs: a module starts once.
fn table(own: &Config) -> Option<&'static Shm> {
    let (mut host, mut app, mut cgroup, mut service) = (vec![], vec![], vec![], vec![]);
    let all = [
        charts::<0>(&CALLS[0]),
        charts::<1>(&CALLS[1]),
        charts::<2>(&CALLS[2]),
        charts::<3>(&CALLS[3]),
    ];
    for call in all {
        if own.get_bool("syscalls", call.option, true) {
            host.push(call.host);
            app.push(call.app);
            cgroup.push(call.cgroup);
            service.push(call.service);
        }
    }
    if host.is_empty() {
        return None;
    }
    let host = ChartDef {
        type_id: "system",
        id: "shared_memory_calls",
        context: "system.shared_memory_calls",
        family: "ipc shared memory",
        title: "Calls to shared memory system calls",
        units: "calls/s",
        priority: 1207,
        dims: host.leak(),
        ..ChartDef::LINE
    };
    Some(Box::leak(Box::new(Counted {
        subject: Subject {
            legacy: "shm",
            legacy_extras: &[],
            core: "shm",
            points: &core::shm,
            processes: Some(ProcessMaps {
                rows: "tbl_pid_shm",
                control: "shm_ctrl",
            }),
        },
        totals: "tbl_shm",
        layout: LAYOUT,
        host: vec![host].leak(),
        defs: Defs {
            app: app.leak(),
            cgroup: cgroup.leak(),
            service: service.leak(),
        },
        host_errors: &[],
        defs_errors: Defs::NONE,
    })))
}

#[cfg(test)]
mod tests {
    use nd_plugin::Rig;

    use super::*;
    use crate::{
        config::Settings,
        modules::counted::fixture::Numbers,
        test_host::{TestHost, settings},
    };

    fn rig(host: &TestHost, numbers: &Numbers<4, 4>) -> Rig {
        let own = &host.shared().module("shm").unwrap().settings.own;
        let table = table(own).unwrap();
        host.rig(|env| table.with_source(env, "shm", Box::new(numbers.clone())))
    }

    /// A host with one application in a cgroup and one in a service, which made the same calls.
    fn started(settings: Settings) -> (TestHost, Rig) {
        let host = TestHost::new("shm", settings, "sql: sqld\n");
        host.begin(10, "sqld");
        host.begin(11, "sshd");
        host.set_cgroups(&[("cgroup_web", &[10]), ("systemd_ssh", &[11])]);
        let numbers = Numbers::new();
        numbers.set_totals([1, 2, 3, 4]);
        numbers.set_row(10, "sqld", [5, 6, 7, 8]);
        numbers.set_row(11, "sshd", [5, 6, 7, 8]);
        let mut rig = rig(&host, &numbers);
        rig.collect().unwrap();
        (host, rig)
    }

    fn value(rig: &Rig, chart: &str, dimension: &str) -> Option<i64> {
        rig.recorder.chart(chart).unwrap().value(dimension)
    }

    #[test]
    fn a_row_of_the_kernel() {
        let mut words: [u32; 14] = std::array::from_fn(|at| at as u32);
        words[5] = u32::from_ne_bytes(*b"sqld");
        words[6..9].fill(0);
        let row = LAYOUT.read(&[words]);
        assert_eq!(&row.name[..5], b"sqld\0");
        assert_eq!(row.counts, [9, 10, 11, 12]);
    }

    #[test]
    fn host_applications_cgroups_and_services() {
        let (_host, rig) = started(settings());
        for (at, (call, dimension)) in (0..).zip([
            ("shmget", "get"),
            ("shmat", "at"),
            ("shmdt", "dt"),
            ("shmctl", "ctl"),
        ]) {
            assert_eq!(
                value(&rig, "system.shared_memory_calls", dimension),
                Some(1 + at)
            );
            let app = format!("app.sql_ebpf_{call}_call");
            assert_eq!(value(&rig, &app, "calls"), Some(5 + at));
            let web = format!("cgroup_web.{call}_call");
            assert_eq!(value(&rig, &web, dimension), Some(5 + at));
            let ssh = format!("systemd_ssh.{call}_call");
            assert_eq!(value(&rig, &ssh, "calls"), Some(5 + at));
        }
    }

    #[test]
    fn a_call_that_is_switched_off_is_not_drawn() {
        let settings = settings();
        settings.own.set_bool("syscalls", "shmat", false);
        let (_host, rig) = started(settings);
        let totals = "system.shared_memory_calls";
        assert_eq!(value(&rig, totals, "at"), None);
        assert_eq!(value(&rig, totals, "dt"), Some(3));
        for chart in [
            "app.sql_ebpf_shmat_call",
            "cgroup_web.shmat_call",
            "systemd_ssh.shmat_call",
        ] {
            assert!(rig.recorder.chart(chart).is_none(), "{chart}");
        }
        assert_eq!(value(&rig, "app.sql_ebpf_shmdt_call", "calls"), Some(7));
    }

    #[test]
    fn nothing_to_draw_when_all_are_off() {
        let own = Config::new();
        for call in CALLS {
            own.set_bool("syscalls", call.option, false);
        }
        assert!(table(&own).is_none());
    }
}
