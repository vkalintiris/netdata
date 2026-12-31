// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/rpc/nfsd`: the NFS server. A section of the file is shown when something in it is not zero.

use super::proc_module;
use crate::{
    ChartDef, Charts, Cx, DynChart, Env, Failure, Instance, KeptFile, Module, ModuleDef,
    Separators, Start, Switch, Value, dim, number,
};

use super::nfs::{counts, section};

pub(super) const MODULE: ModuleDef =
    proc_module("/proc/net/rpc/nfsd", "nfsd", Start::Module(start));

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
/// The operations of NFS v4, by their numbers in the protocol.
const PROC4OPS: [&str; 76] = [
    "unused_op0",
    "unused_op1",
    "future_op2",
    "access",
    "close",
    "commit",
    "create",
    "delegpurge",
    "delegreturn",
    "getattr",
    "getfh",
    "link",
    "lock",
    "lockt",
    "locku",
    "lookup",
    "lookup_root",
    "nverify",
    "open",
    "openattr",
    "open_confirm",
    "open_downgrade",
    "putfh",
    "putpubfh",
    "putrootfh",
    "read",
    "readdir",
    "readlink",
    "remove",
    "rename",
    "renew",
    "restorefh",
    "savefh",
    "secinfo",
    "setattr",
    "setclientid",
    "setclientid_confirm",
    "verify",
    "write",
    "release_lockowner",
    "backchannel_ctl",
    "bind_conn_to_session",
    "exchange_id",
    "create_session",
    "destroy_session",
    "free_stateid",
    "get_dir_delegation",
    "getdeviceinfo",
    "getdevicelist",
    "layoutcommit",
    "layoutget",
    "layoutreturn",
    "secinfo_no_name",
    "sequence",
    "set_ssv",
    "test_stateid",
    "want_delegation",
    "destroy_clientid",
    "reclaim_complete",
    "allocate",
    "copy",
    "copy_notify",
    "deallocate",
    "ioadvise",
    "layouterror",
    "layoutstats",
    "offload_cancel",
    "offload_status",
    "read_plus",
    "seek",
    "write_same",
    "clone",
    "getxattr",
    "setxattr",
    "listxattrs",
    "removexattr",
];

#[derive(Default)]
struct Sample {
    /// hits, misses, not cached
    cache: Option<[u64; 3]>,
    /// Stale handles.
    stale: Option<u64>,
    /// Bytes read and written.
    io: Option<[u64; 2]>,
    threads: Option<u64>,
    /// packets, udp, tcp, connections
    net: Option<[u64; 4]>,
    /// calls, bad, of bad format, of bad authentication, of bad client
    rpc: Option<[u64; 5]>,
    /// The procedures of NFS v4: null and compound.
    proc4: Option<[u64; 2]>,
}

const fn nfsd(base: ChartDef<Sample>) -> ChartDef<Sample> {
    ChartDef {
        type_id: "nfsd",
        ..base
    }
}

const fn on(name: &'static str) -> Switch {
    Switch::YesNo(name, true)
}

static CHARTS: [ChartDef<Sample>; 7] = [
    ChartDef {
        id: "readcache",
        family: "cache",
        title: "NFS Server Read Cache",
        units: "reads/s",
        priority: 2200,
        switch: on("read cache"),
        dims: &[
            dim("hits").incremental(|s| Value::or_gap(s.cache.map(|c| c[0]))),
            dim("misses").incremental(|s| Value::or_gap(s.cache.map(|c| c[1]))),
            dim("nocache").incremental(|s| Value::or_gap(s.cache.map(|c| c[2]))),
        ],
        ..nfsd(ChartDef::STACKED)
    },
    ChartDef {
        id: "filehandles",
        family: "filehandles",
        title: "NFS Server File Handles",
        units: "handles/s",
        priority: 2201,
        switch: on("file handles"),
        dims: &[dim("stale").absolute(|s| Value::or_gap(s.stale))],
        ..nfsd(ChartDef::LINE)
    },
    ChartDef {
        id: "io",
        family: "io",
        title: "NFS Server I/O",
        units: "kilobytes/s",
        priority: 2202,
        switch: on("I/O"),
        dims: &[
            dim("read")
                .scale(1, 1000)
                .incremental(|s| Value::or_gap(s.io.map(|io| io[0]))),
            dim("write")
                .scale(-1, 1000)
                .incremental(|s| Value::or_gap(s.io.map(|io| io[1]))),
        ],
        ..nfsd(ChartDef::AREA)
    },
    ChartDef {
        id: "threads",
        family: "threads",
        title: "NFS Server Threads",
        units: "threads",
        priority: 2203,
        switch: on("threads"),
        dims: &[dim("threads").absolute(|s| Value::or_gap(s.threads))],
        ..nfsd(ChartDef::LINE)
    },
    ChartDef {
        id: "net",
        family: "network",
        title: "NFS Server Network Statistics",
        units: "packets/s",
        priority: 2207,
        switch: on("network"),
        dims: &[
            dim("udp").incremental(|s| Value::or_gap(s.net.map(|n| n[1]))),
            dim("tcp").incremental(|s| Value::or_gap(s.net.map(|n| n[2]))),
        ],
        ..nfsd(ChartDef::STACKED)
    },
    ChartDef {
        id: "rpc",
        family: "rpc",
        title: "NFS Server Remote Procedure Calls Statistics",
        units: "calls/s",
        priority: 2208,
        switch: on("rpc"),
        dims: &[
            dim("calls").incremental(|s| Value::or_gap(s.rpc.map(|r| r[0]))),
            dim("bad_format")
                .scale(-1, 1)
                .incremental(|s| Value::or_gap(s.rpc.map(|r| r[2]))),
            dim("bad_auth")
                .scale(-1, 1)
                .incremental(|s| Value::or_gap(s.rpc.map(|r| r[3]))),
        ],
        ..nfsd(ChartDef::LINE)
    },
    ChartDef {
        id: "proc4",
        family: "nfsv4rpc",
        title: "NFS v4 Server Remote Procedure Calls",
        units: "calls/s",
        priority: 2211,
        switch: on("NFS v4 procedures"),
        dims: &[
            dim("null").incremental(|s| Value::or_gap(s.proc4.map(|p| p[0]))),
            // the id that it was published with
            dim("read")
                .named("compound")
                .incremental(|s| Value::or_gap(s.proc4.map(|p| p[1]))),
        ],
        ..nfsd(ChartDef::STACKED)
    },
];

const fn calls(
    id: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    option: &'static str,
) -> ChartDef<()> {
    ChartDef {
        type_id: "nfsd",
        id,
        family,
        title,
        units,
        priority,
        switch: on(option),
        ..ChartDef::STACKED
    }
}

static CALLS: [ChartDef<()>; 3] = [
    calls(
        "proc2",
        "nfsv2rpc",
        "NFS v2 Server Remote Procedure Calls",
        "calls/s",
        2209,
        "NFS v2 procedures",
    ),
    calls(
        "proc3",
        "nfsv3rpc",
        "NFS v3 Server Remote Procedure Calls",
        "calls/s",
        2210,
        "NFS v3 procedures",
    ),
    calls(
        "proc4ops",
        "nfsv4ops",
        "NFS v4 Server Operations",
        "operations/s",
        2212,
        "NFS v4 operations",
    ),
];

struct Nfsd {
    file: KeptFile,
    charts: Charts<Sample>,
    proc2: DynChart,
    proc3: DynChart,
    proc4ops: DynChart,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let path = env.path("filename to monitor", "/proc/net/rpc/nfsd");
    let file = KeptFile::open(path)?;
    let [proc2, proc3, proc4ops] = &CALLS;
    let chart = |def| env.dynamic(def).chart(Instance::default());
    Ok(Box::new(Nfsd {
        charts: env.table(&CHARTS).charts(Instance::default()),
        proc2: chart(proc2),
        proc3: chart(proc3),
        proc4ops: chart(proc4ops),
        file,
    }))
}

impl Module for Nfsd {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let mut sample = Sample::default();
        for line in self.file.read()?.lines() {
            let mut words = Separators::SPACE.words(line);
            match words.next() {
                Some("rc") => sample.cache = section(words),
                // the other counters of the line were never used and are always zero
                Some("fh") => {
                    let fh: Option<[u64; 5]> = section(words);
                    sample.stale = fh.map(|fh| fh[0]).filter(|stale| *stale != 0);
                }
                Some("io") => sample.io = section(words),
                // the histogram after the number is gone since 2009; no threads is a number too
                Some("th") => {
                    sample.threads = (words.clone().count() >= 12)
                        .then(|| words.next().map(number))
                        .flatten()
                }
                Some("net") => sample.net = section(words),
                Some("rpc") => sample.rpc = section(words),
                Some("proc2") => counts(&mut self.proc2, cx, PROC2.into_iter(), words),
                Some("proc3") => counts(&mut self.proc3, cx, PROC3.into_iter(), words),
                // how many there are, and then those
                Some("proc4") => sample.proc4 = section(words.skip(1)),
                Some("proc4ops") => counts(&mut self.proc4ops, cx, PROC4OPS.into_iter(), words),
                _ => {}
            }
        }
        self.charts.update(cx, &sample);
        Ok(())
    }
}
