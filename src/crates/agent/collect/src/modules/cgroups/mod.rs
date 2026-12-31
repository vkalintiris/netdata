// SPDX-License-Identifier: GPL-3.0-or-later
//! Cgroups: containers, virtual machines and systemd services.
//!
//! Two threads. `CGDISCOVER` walks the tree now and then, asks helpers for names and interfaces, and publishes what it
//! knows in the [`Registry`]. `P[cgroups]` runs at each tick and works from the last [`Snapshot`], so that a helper that
//! hangs does not stop the collection.

mod charts;
mod collector;
mod config;
mod detect;
mod discovery;
mod ebpf;
mod function;
mod helpers;
pub mod ipc;
mod labels;
mod orchestrator;
mod read;
mod record;
#[cfg(test)]
mod tests;
mod walk;

use std::time::Instant;

use collector::Collector;
pub use config::{NAME_TIMEOUT, NAME_TIMEOUT_VARIABLE, name_timeout_ms};
pub use discovery::Discovery;
pub(crate) use function::{CONTAINERS_HELP, Row, SERVICES_HELP, table};
pub use record::{Cgroup, Disabled, Hierarchy, Orchestrator, Registry, Snapshot, State, directory};
use record::{LookupCounts, Why};

use crate::{
    Body, ChartDef, Clock, Env, Failure, Instance, ModuleDef, Start, Tick, Value, Worker, dim,
};

pub const MODULE: ModuleDef = ModuleDef {
    name: "cgroups",
    job: "cgroups",
    plugin: "cgroups.plugin",
    module: "/sys/fs/cgroup",
    master_switch: None,
    switch_section: "plugins",
    enabled: true,
    patience: 0,
    own_section: "plugin:cgroups",
    thread: "P[cgroups]",
    start: Start::LoopWithRows(start, |shared| shared.cgroup_rows.clear()),
};

/// Scans since the start: by the time, and because a lookup asked.
struct Scans {
    timed: u64,
    lookup: u64,
}

static SCANS: [ChartDef<Scans>; 1] = [ChartDef {
    type_id: "netdata",
    id: "collector_cgroups_discovery_scans",
    context: "netdata.collector.cgroups.discovery.scans",
    family: "discovery",
    title: "cgroups Discovery Scans",
    units: "scans/s",
    priority: 43002,
    dims: &[
        dim("discovery_scans_natural").incremental(|s: &Scans| s.timed.into()),
        dim("discovery_scans_opportunistic").incremental(|s: &Scans| Value::from(s.lookup)),
    ],
    ..ChartDef::LINE
}];

macro_rules! counted {
    ($name:literal, $value:expr) => {
        dim($name).incremental(|c: &LookupCounts| Value::from($value(c)))
    };
}

/// The buckets of [`LookupCounts::durations`].
macro_rules! took {
    ($name:literal, $at:literal) => {
        counted!($name, |c: &LookupCounts| c.durations[$at])
    };
}

static LOOKUPS: [ChartDef<LookupCounts>; 2] = [
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_cgroups_lookup_server_requests",
        context: "netdata.collector.ipc.cgroups_lookup.server.requests",
        family: "ipc",
        title: "CGROUPS_LOOKUP Server Requests",
        units: "requests/s",
        priority: 43000,
        dims: &[
            counted!("requests_responded", |c: &LookupCounts| c.responded),
            counted!("requests_error", |c: &LookupCounts| c.failed),
            counted!("lookup_miss_signals_sent", |c: &LookupCounts| c.signalled),
            counted!("lookup_miss_signals_coalesced", |c: &LookupCounts| c
                .coalesced),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_cgroups_lookup_server_request_duration_ms",
        context: "netdata.collector.ipc.cgroups_lookup.server.request_duration_ms",
        family: "ipc",
        title: "CGROUPS_LOOKUP Server Request Duration Histogram",
        units: "requests/s",
        priority: 43001,
        dims: &[
            took!("le_1ms", 0),
            took!("le_5ms", 1),
            took!("le_10ms", 2),
            took!("le_50ms", 3),
            took!("le_100ms", 4),
            took!("le_500ms", 5),
            took!("le_1000ms", 6),
            took!("gt_1000ms", 7),
        ],
        ..ChartDef::LINE
    },
];

fn in_kubernetes() -> bool {
    let set = |name| std::env::var_os(name).is_some();
    set("KUBERNETES_SERVICE_HOST") && set("KUBERNETES_SERVICE_PORT")
}

fn discover(mut discovery: Discovery, env: &Env, worker: &Worker) {
    let registry = &env.setup.shared.cgroups;
    let mut why = Why::Time;
    let mut work = |why: Why| {
        registry.count(why);
        worker.work(Tick::read(discovery.update_every()), |_| discovery.scan());
        Instant::now() + discovery.scan_every()
    };
    loop {
        let mut next = work(why);
        // one that was asked for during the scan is done at once, and no more, so that lookups cannot keep it busy
        if !worker.stop.is_set() && registry.take_lookup() {
            next = work(Why::Lookup);
            registry.take_lookup();
        }
        let Some(woken) = registry.wait(&worker.stop, next) else {
            return;
        };
        why = woken;
    }
}

fn start(env: &Env) -> Result<Body, Failure> {
    let discovery = Discovery::new(env, in_kubernetes());
    let update_every = discovery.update_every();
    let scans = env.table(&SCANS);
    let lookups = env.table(&LOOKUPS);
    let of_discovery = env.clone();
    env.spawn("CGDISCOVER", move |worker| {
        discover(discovery, &of_discovery, worker);
    });
    match ipc::Endpoint::from_environment() {
        Some(endpoint) => ipc::serve(env, &endpoint),
        None => tracing::warn!(
            "no NETDATA_RUN_DIR or NETDATA_INVOCATION_ID: other plugins are told nothing of cgroups"
        ),
    }
    // other sources of values for each cgroup are added here
    let mut collector = Collector::new(env, vec![Box::new(ebpf::Charts::new(env))]);
    let env = env.clone();
    Ok(Box::new(move |worker: &Worker| {
        let mut chart = scans.charts(Instance::default());
        let mut served = lookups.charts(Instance::default());
        let mut clock = Clock::new(update_every);
        while let Some(tick) = worker.next(&mut clock) {
            worker.work(tick, |cx| {
                let (timed, lookup) = env.setup.shared.cgroups.scans();
                collector.collect(cx);
                chart.update(cx, &Scans { timed, lookup });
                served.update(cx, &env.setup.shared.cgroups.lookups.counts());
            });
        }
    }))
}
