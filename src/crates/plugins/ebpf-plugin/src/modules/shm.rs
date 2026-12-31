// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls of the four system calls for shared memory of System V: `shmget`, `shmat`, `shmdt` and `shmctl`. The programs run where the kernel
//! enters each of them, and count under the process that calls.

use nd_plugin::{ChartDef, ChartType, Dim, Env, Failure, Module, dim};

use super::counted::Counted;
use crate::{
    Shared, core,
    owners::Defs,
    process_rows::{Field, Layout},
    programs::{ProcessMaps, Subject},
};

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    SHM.start(env, "shm")
}

/// The calls, in this order everywhere: `shmget`, `shmat`, `shmdt`, `shmctl`.
type Calls = [u64; 4];

static SHM: Counted<4, 14, 4> = Counted {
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
    // `netdata_shm_t` of the programs
    layout: Layout {
        name: 5,
        counters: [
            Field::Word(9),
            Field::Word(10),
            Field::Word(11),
            Field::Word(12),
        ],
    },
    host: &[ChartDef {
        type_id: "system",
        id: "shared_memory_calls",
        context: "system.shared_memory_calls",
        family: "ipc shared memory",
        title: "Calls to shared memory system calls",
        units: "calls/s",
        priority: 1207,
        dims: &[
            dim("get").incremental(|s| s.now[0].into()),
            dim("at").incremental(|s| s.now[1].into()),
            dim("dt").incremental(|s| s.now[2].into()),
            dim("ctl").incremental(|s| s.now[3].into()),
        ],
        ..ChartDef::LINE
    }],
    defs: Defs {
        app: &[
            app("{}_ebpf_shmget_call", "app.ebpf_shmget_call", GET),
            app("{}_ebpf_shmat_call", "app.ebpf_shmat_call", AT),
            app("{}_ebpf_shmdt_call", "app.ebpf_shmdt_call", DT),
            app("{}_ebpf_shmctl_call", "app.ebpf_shmctl_call", CTL),
        ],
        cgroup: &[
            cgroup("shmget_call", "cgroup.shmget", GET),
            cgroup("shmat_call", "cgroup.shmat", AT),
            cgroup("shmdt_call", "cgroup.shmdt", DT),
            cgroup("shmctl_call", "cgroup.shmctl", CTL),
        ],
        service: &[
            service("shmget_call", "systemd.service.shmget", GET),
            service("shmat_call", "systemd.service.shmat", AT),
            service("shmdt_call", "systemd.service.shmdt", DT),
            service("shmctl_call", "systemd.service.shmctl", CTL),
        ],
    },
    host_errors: &[],
    defs_errors: Defs::NONE,
};

/// What the charts of one call have in common.
#[derive(Clone, Copy)]
struct Call {
    title: &'static str,
    /// Among the charts of the four calls.
    place: i32,
    /// Of applications and services.
    calls: &'static [Dim<Calls>],
    /// Of a cgroup, where it has the name of the call.
    named: &'static [Dim<Calls>],
}

const GET: Call = Call {
    title: "Calls to syscall shmget(2).",
    place: 0,
    calls: &[dim("calls").incremental(|s| s[0].into())],
    named: &[dim("get").incremental(|s| s[0].into())],
};
const AT: Call = Call {
    title: "Calls to syscall shmat(2).",
    place: 1,
    calls: &[dim("calls").incremental(|s| s[1].into())],
    named: &[dim("at").incremental(|s| s[1].into())],
};
const DT: Call = Call {
    title: "Calls to syscall shmdt(2).",
    place: 2,
    calls: &[dim("calls").incremental(|s| s[2].into())],
    named: &[dim("dt").incremental(|s| s[2].into())],
};
const CTL: Call = Call {
    title: "Calls to syscall shmctl(2).",
    place: 3,
    calls: &[dim("calls").incremental(|s| s[3].into())],
    named: &[dim("ctl").incremental(|s| s[3].into())],
};

const fn app(id: &'static str, context: &'static str, call: Call) -> ChartDef<Calls> {
    ChartDef {
        type_id: "app",
        ..service(id, context, call)
    }
}

const fn cgroup(id: &'static str, context: &'static str, call: Call) -> ChartDef<Calls> {
    ChartDef {
        priority: 45800 + call.place,
        kind: ChartType::Line,
        dims: call.named,
        ..service(id, context, call)
    }
}

const fn service(id: &'static str, context: &'static str, call: Call) -> ChartDef<Calls> {
    ChartDef {
        type_id: "{}",
        id,
        context,
        title: call.title,
        priority: 20191 + call.place,
        family: "ipc shm",
        units: "calls/s",
        dims: call.calls,
        ..ChartDef::STACKED
    }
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
        host.rig(|env| SHM.with_source(env, "shm", Box::new(numbers.clone())))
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
        let row = SHM.layout.read(&[words]);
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
}
