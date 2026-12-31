// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/rpc/nfs`: the NFS client. A section of the file is shown when something in it is not zero.

use nd_base::Algorithm;

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, DimensionSpec, DynChart, DynDim, Env, Failure, Instance, KeptFile,
    Module, ModuleDef, Separators, Start, Switch, Value, dim, number,
};

pub(super) const MODULE: ModuleDef = proc_module("/proc/net/rpc/nfs", "nfs", Start::Module(start));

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
/// The procedures of NFS v4 of all kernels, in the order in which the newest one counts them. See [`procedures_of_v4`].
const PROC4: [&str; 71] = [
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
    "zero_range",
    "layoutstats",
    "clone",
    "copy",
    "offload_cancel",
    "lookupp",
    "layouterror",
    "copy_notify",
    "getxattr",
    "setxattr",
    "listxattrs",
    "removexattr",
    "read_plus",
    "offload_status",
];

/// The names of a kernel that counts `count` procedures. Most were added at the end of the list, so an older kernel has
/// its first names; three were put between others: `fsid_present` in Linux 3.13, `offload_cancel` in 4.19 (4.15 to 4.18
/// have `lookupp` at its place) and `zero_range` in 6.16.
fn procedures_of_v4(count: u64) -> impl Iterator<Item = &'static str> + Clone {
    // with 38 or less a kernel is built without NFS v4.1 and its list ends before them all
    let without_fsid_present = 38 < count && count < 54;
    PROC4.into_iter().filter(move |name| match *name {
        "fsid_present" => !without_fsid_present,
        "offload_cancel" => count != 61,
        "zero_range" => count >= 71,
        _ => true,
    })
}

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

/// The counts of procedures or operations. `words` are how many follow, and one for each name. A kernel may know fewer or
/// more than `names`.
pub(super) fn counts<'a>(
    chart: &mut DynChart,
    cx: &Cx<'_>,
    names: impl Iterator<Item = &'static str> + Clone,
    words: impl Iterator<Item = &'a str> + Clone,
) {
    let values = words.skip(1).map(number);
    if names
        .clone()
        .zip(values.clone())
        .all(|(_, value)| value == 0)
    {
        return;
    }
    let dims = names.zip(values).map(|(name, value)| DynDim {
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
                Some("proc2") => counts(&mut self.proc2, cx, PROC2.into_iter(), words),
                Some("proc3") => counts(&mut self.proc3, cx, PROC3.into_iter(), words),
                Some("proc4") => {
                    let count = words.clone().next().map_or(0, number);
                    counts(&mut self.proc4, cx, procedures_of_v4(count), words);
                }
                _ => {}
            }
        }
        self.charts.update(cx, &sample);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names at these places, from 0.
    fn at(count: u64, places: [usize; 3]) -> [&'static str; 3] {
        let names: Vec<_> = procedures_of_v4(count).collect();
        places.map(|place| names.get(place).copied().unwrap_or(""))
    }

    #[test]
    fn procedures_of_v4_by_the_version_of_the_kernel() {
        // Linux 3.10, 3.13, 4.4
        assert_eq!(
            at(53, [36, 37, 52]),
            ["secinfo", "exchange_id", "destroy_clientid"]
        );
        assert_eq!(
            at(54, [36, 37, 53]),
            ["secinfo", "fsid_present", "destroy_clientid"]
        );
        assert_eq!(at(59, [56, 57, 58]), ["deallocate", "layoutstats", "clone"]);
        // 4.18, 4.19
        assert_eq!(at(61, [58, 59, 60]), ["clone", "copy", "lookupp"]);
        assert_eq!(at(62, [59, 60, 61]), ["copy", "offload_cancel", "lookupp"]);
        // 6.12, 6.16
        assert_eq!(at(69, [57, 58, 68]), ["layoutstats", "clone", "read_plus"]);
        assert_eq!(
            at(71, [57, 58, 70]),
            ["zero_range", "layoutstats", "offload_status"]
        );
    }
}
