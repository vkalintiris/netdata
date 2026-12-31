// SPDX-License-Identifier: GPL-3.0-or-later
//! Pages that are read from swap space and written to it. The programs run at the functions of the kernel that bring a page back
//! (`swap_readpage`, now `swap_read_folio`) and send it away (`swap_writepage`), and count under the process for which the kernel does it.

use nd_plugin::{ChartDef, ChartType, Env, Failure, Module, dim};

use super::counted::{Counted, Host};
use crate::{
    Shared, core,
    owners::Defs,
    process_rows::{Field, Layout},
    programs::{ProcessMaps, Subject},
};

pub fn start(env: &Env<Shared>) -> Result<Box<dyn Module>, Failure> {
    SWAP.start(env, "swap")
}

/// The counters are the reads and the writes, for the host and for each process.
static SWAP: Counted<2, 12, 2> = Counted {
    subject: Subject {
        legacy: "swap",
        legacy_extras: &[],
        core: "swap",
        points: &core::swap,
        processes: Some(ProcessMaps {
            rows: "tbl_pid_swap",
            control: "swap_ctrl",
        }),
    },
    totals: "tbl_swap",
    layout: Layout {
        name: 5,
        counters: [Field::Word(9), Field::Word(10)],
    },
    host: &[ChartDef {
        type_id: "mem",
        id: "swapcalls",
        context: "mem.swapcalls",
        family: "swap",
        title: "Calls to access swap memory",
        units: "calls/s",
        priority: 1037,
        dims: &[
            dim("read").incremental(
                |Host {
                     now: [reads, _], ..
                 }| (*reads).into(),
            ),
            dim("write").incremental(
                |Host {
                     now: [_, writes], ..
                 }| (*writes).into(),
            ),
        ],
        ..ChartDef::LINE
    }],
    defs: Defs {
        app: &[
            ChartDef {
                type_id: "app",
                id: "{}_ebpf_call_swap_readpage",
                context: "app.ebpf_call_swap_readpage",
                family: "mem",
                priority: 20070,
                ..READS
            },
            ChartDef {
                type_id: "app",
                id: "{}_ebpf_call_swap_writepage",
                context: "app.ebpf_call_swap_writepage",
                family: "mem",
                priority: 20071,
                ..WRITES
            },
        ],
        cgroup: &[
            ChartDef {
                context: "cgroup.swap_read",
                priority: 45100,
                kind: ChartType::Line,
                dims: &[dim("read").incremental(|[reads, _]| (*reads).into())],
                ..READS
            },
            ChartDef {
                context: "cgroup.swap_write",
                priority: 45101,
                kind: ChartType::Line,
                dims: &[dim("write").incremental(|[_, writes]| (*writes).into())],
                ..WRITES
            },
        ],
        service: &[
            ChartDef {
                context: "systemd.service.swap_read",
                priority: 20191,
                ..READS
            },
            ChartDef {
                context: "systemd.service.swap_write",
                priority: 20192,
                ..WRITES
            },
        ],
    },
    host_errors: &[],
    defs_errors: Defs::NONE,
};

const READS: ChartDef<[u64; 2]> = ChartDef {
    type_id: "{}",
    id: "swap_read_call",
    family: "swap",
    title: "Calls to function swap_readpage.",
    units: "calls/s",
    dims: &[dim("calls").incremental(|[reads, _]| (*reads).into())],
    ..ChartDef::STACKED
};

const WRITES: ChartDef<[u64; 2]> = ChartDef {
    id: "swap_write_call",
    title: "Calls to function swap_writepage.",
    dims: &[dim("calls").incremental(|[_, writes]| (*writes).into())],
    ..READS
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        modules::counted::fixture::Numbers,
        test_host::{TestHost, settings},
    };

    fn rig(host: &TestHost, numbers: &Numbers<2, 2>) -> nd_plugin::Rig {
        host.rig(|env| SWAP.with_source(env, "swap", Box::new(numbers.clone())))
    }

    #[test]
    fn host_applications_cgroups_and_services() {
        let host = TestHost::new("swap", settings(), "sql.db: sqld\n");
        host.begin(10, "sqld");
        host.begin(11, "sshd");
        host.set_cgroups(&[("cgroup_web", &[10]), ("systemd_ssh", &[11])]);
        let numbers = Numbers::new();
        numbers.set_totals([7, 9]);
        numbers.set_row(10, "sqld", [3, 4]);
        numbers.set_row(11, "sshd", [1, 0]);

        let mut rig = rig(&host, &numbers);
        rig.collect().unwrap();
        let chart = |id: &str| rig.recorder.chart(id).unwrap();
        let swap = chart("mem.swapcalls");
        assert_eq!(
            (swap.value("read"), swap.value("write")),
            (Some(7), Some(9))
        );
        let reads = chart("app.sql_db_ebpf_call_swap_readpage");
        assert_eq!(reads.value("calls"), Some(3));
        assert_eq!(reads.label("app_group"), Some("sql.db"));
        let writes = chart("app.sql_db_ebpf_call_swap_writepage");
        assert_eq!(writes.value("calls"), Some(4));
        assert_eq!(
            chart("app.other_ebpf_call_swap_readpage").value("calls"),
            Some(1)
        );

        let web = chart("cgroup_web.swap_write_call");
        assert_eq!(web.value("write"), Some(4));
        assert_eq!(web.label("cgroup_name"), Some("web"));
        let ssh = chart("systemd_ssh.swap_read_call");
        assert_eq!(ssh.value("calls"), Some(1));
        assert_eq!(ssh.label("service_name"), Some("ssh"));

        let module = host.shared().module("swap").unwrap();
        assert_eq!((module.rows.get(), module.inserted.get()), (2, 2));
    }

    #[test]
    fn what_an_ended_process_did_stays() {
        let host = TestHost::new("swap", settings(), "sql: sqld\n");
        host.begin(10, "sqld");
        let numbers = Numbers::new();
        numbers.set_row(10, "sqld", [3, 0]);
        // began and ended before anybody saw it
        numbers.set_row(99, "sqld", [5, 0]);
        let mut rig = rig(&host, &numbers);
        rig.collect().unwrap();
        let reads = |rig: &nd_plugin::Rig| {
            let chart = rig.recorder.chart("app.sql_ebpf_call_swap_readpage");
            chart.unwrap().value("calls")
        };
        assert_eq!(reads(&rig), Some(8));

        numbers.set_row(10, "sqld", [4, 0]);
        host.end(10);
        rig.after(10).unwrap();
        assert_eq!(reads(&rig), Some(9));
        rig.after(10).unwrap();
        assert!(numbers.processes().is_empty());
        assert_eq!(reads(&rig), Some(9));

        // its id again
        host.begin(10, "sqld");
        numbers.set_row(10, "sqld", [2, 0]);
        rig.after(10).unwrap();
        assert_eq!(reads(&rig), Some(11));
    }

    #[test]
    fn what_happened_before_the_cgroup_was_known_counts() {
        let host = TestHost::new("swap", settings(), "");
        host.begin(10, "sqld");
        let numbers = Numbers::new();
        numbers.set_row(10, "sqld", [3, 0]);
        let mut rig = rig(&host, &numbers);
        rig.collect().unwrap();
        host.set_cgroups(&[("cgroup_web", &[10])]);
        numbers.set_row(10, "sqld", [4, 0]);
        rig.after(10).unwrap();
        let live = |rig: &nd_plugin::Rig| rig.recorder.live();
        let web = rig.recorder.chart("cgroup_web.swap_read_call").unwrap();
        assert_eq!(web.value("read"), Some(4));

        host.set_cgroups(&[("cgroup_other", &[])]);
        rig.after(10).unwrap();
        assert!(!live(&rig).contains(&"cgroup_web.swap_read_call".into()));
    }
}
