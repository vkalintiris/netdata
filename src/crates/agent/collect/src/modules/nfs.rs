// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/rpc/nfs`: the NFS client. A section of the file is shown when something in it is not zero.

use nd_base::Algorithm;

use crate::{
    ChartDef, Charts, Cx, DimensionSpec, DynChart, DynDim, Env, Failure, Instance, KeptFile,
    Module, ModuleDef, Separators, Start, Switch, Value, dim, number,
};

pub(super) const MODULE: ModuleDef =
    ModuleDef::proc("/proc/net/rpc/nfs", "nfs", Start::Module(start));

const PROC2: [&str; 18] = [
    "null", "getattr", "setattr", "root", "lookup", "readlink", "read", "wrcache", "write",
    "create", "remove", "rename", "link", "symlink", "mkdir", "rmdir", "readdir", "fsstat",
];
const PROC3: [&str; 22] = [
    "null",
    "getattr",
    "setattr",
    "lookup",
    "access",
    "readlink",
    "read",
    "write",
    "create",
    "mkdir",
    "symlink",
    "mknod",
    "remove",
    "rmdir",
    "rename",
    "link",
    "readdir",
    "readdirplus",
    "fsstat",
    "fsinfo",
    "pathconf",
    "commit",
];
const PROC4: [&str; 59] = [
    "null",
    "read",
    "write",
    "commit",
    "open",
    "open_conf",
    "open_noat",
    "open_dgrd",
    "close",
    "setattr",
    "fsinfo",
    "renew",
    "setclntid",
    "confirm",
    "lock",
    "lockt",
    "locku",
    "access",
    "getattr",
    "lookup",
    "lookup_root",
    "remove",
    "rename",
    "link",
    "symlink",
    "create",
    "pathconf",
    "statfs",
    "readlink",
    "readdir",
    "server_caps",
    "delegreturn",
    "getacl",
    "setacl",
    "fs_locations",
    "rel_lkowner",
    "secinfo",
    "fsid_present",
    "exchange_id",
    "create_session",
    "destroy_session",
    "sequence",
    "get_lease_time",
    "reclaim_comp",
    "layoutget",
    "getdevinfo",
    "layoutcommit",
    "layoutreturn",
    "secinfo_no",
    "test_stateid",
    "free_stateid",
    "getdevicelist",
    "bind_conn_to_ses",
    "destroy_clientid",
    "seek",
    "allocate",
    "deallocate",
    "layoutstats",
    "clone",
];

/// The numbers of a line, when there are enough of them and they are not all zero. `words` are those after its name.
pub(super) fn section<'a, const N: usize>(
    words: impl Iterator<Item = &'a str>,
) -> Option<[u64; N]> {
    let mut words = words.map(number);
    let mut all = [0; N];
    for value in &mut all {
        *value = words.next()?;
    }
    all.iter().any(|value| *value != 0).then_some(all)
}

/// The counts of procedures or operations: how many follow, and one for each name. A kernel may know fewer or more than
/// `names`.
pub(super) fn counts<'a>(
    chart: &mut DynChart,
    cx: &Cx<'_>,
    names: &'static [&'static str],
    words: impl Iterator<Item = &'a str> + Clone,
) {
    let values = words.skip(1).map(number);
    if values.clone().take(names.len()).all(|value| value == 0) {
        return;
    }
    let dims = names.iter().zip(values).map(|(name, value)| DynDim {
        spec: DimensionSpec {
            id: name,
            name: "",
            algorithm: Algorithm::Incremental,
            multiplier: 1,
            divisor: 1,
            hidden: false,
        },
        value: value.into(),
    });
    chart.update(cx, dims);
}

#[derive(Default)]
struct Sample {
    /// packets, udp, tcp, connections
    net: Option<[u64; 4]>,
    /// calls, retransmits, refreshes of the authentication
    rpc: Option<[u64; 3]>,
}

static CHARTS: [ChartDef<Sample>; 2] = [
    ChartDef {
        type_id: "nfs",
        id: "net",
        family: "network",
        title: "NFS Client Network",
        units: "operations/s",
        priority: 2307,
        switch: Switch::YesNo("network", true),
        dims: &[
            dim("udp").incremental(|s| Value::or_gap(s.net.map(|n| n[1]))),
            dim("tcp").incremental(|s| Value::or_gap(s.net.map(|n| n[2]))),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "nfs",
        id: "rpc",
        family: "rpc",
        title: "NFS Client Remote Procedure Calls Statistics",
        units: "calls/s",
        priority: 2308,
        switch: Switch::YesNo("rpc", true),
        dims: &[
            dim("calls").incremental(|s| Value::or_gap(s.rpc.map(|r| r[0]))),
            dim("retransmits")
                .scale(-1, 1)
                .incremental(|s| Value::or_gap(s.rpc.map(|r| r[1]))),
            dim("auth_refresh")
                .scale(-1, 1)
                .incremental(|s| Value::or_gap(s.rpc.map(|r| r[2]))),
        ],
        ..ChartDef::LINE
    },
];

const fn procedures(
    id: &'static str,
    family: &'static str,
    title: &'static str,
    priority: i32,
    option: &'static str,
) -> ChartDef<()> {
    ChartDef {
        type_id: "nfs",
        id,
        family,
        title,
        units: "calls/s",
        priority,
        switch: Switch::YesNo(option, true),
        ..ChartDef::STACKED
    }
}

static PROCEDURES: [ChartDef<()>; 3] = [
    procedures(
        "proc2",
        "nfsv2rpc",
        "NFS v2 Client Remote Procedure Calls",
        2309,
        "NFS v2 procedures",
    ),
    procedures(
        "proc3",
        "nfsv3rpc",
        "NFS v3 Client Remote Procedure Calls",
        2310,
        "NFS v3 procedures",
    ),
    procedures(
        "proc4",
        "nfsv4rpc",
        "NFS v4 Client Remote Procedure Calls",
        2311,
        "NFS v4 procedures",
    ),
];

struct Nfs {
    file: KeptFile,
    charts: Charts<Sample>,
    proc2: DynChart,
    proc3: DynChart,
    proc4: DynChart,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/net/rpc/nfs");
    let file = KeptFile::open(path)?;
    let [proc2, proc3, proc4] = &PROCEDURES;
    let chart = |def| env.dynamic(def).chart(Instance::default());
    Ok(Box::new(Nfs {
        charts: env.table(&CHARTS).charts(Instance::default()),
        proc2: chart(proc2),
        proc3: chart(proc3),
        proc4: chart(proc4),
        file,
    }))
}

impl Module for Nfs {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut sample = Sample::default();
        for line in self.file.read()?.lines() {
            let mut words = Separators::SPACE.words(line);
            match words.next() {
                Some("net") => sample.net = section(words),
                Some("rpc") => sample.rpc = section(words),
                Some("proc2") => counts(&mut self.proc2, cx, &PROC2, words),
                Some("proc3") => counts(&mut self.proc3, cx, &PROC3, words),
                Some("proc4") => counts(&mut self.proc4, cx, &PROC4, words),
                _ => {}
            }
        }
        self.charts.update(cx, &sample);
        Ok(())
    }
}
