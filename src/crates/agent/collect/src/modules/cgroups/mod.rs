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
pub use discovery::Discovery;
pub(crate) use function::{CONTAINERS_HELP, Row, SERVICES_HELP, table};
use record::Why;
pub use record::{Cgroup, Disabled, Hierarchy, Orchestrator, Registry, Snapshot, State, directory};

use crate::{
    Body, ChartDef, Clock, Env, Failure, Instance, ModuleDef, Start, Tick, Value, Worker, dim,
};

pub const MODULE: ModuleDef = ModuleDef {
    name: "cgroups",
    job: "cgroups",
    plugin: "cgroups.plugin",
    module: "/sys/fs/cgroup",
    switch_section: "plugins",
    enabled: true,
    own_section: "plugin:cgroups",
    thread: "P[cgroups]",
    start: Start::Loop(start),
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
        let mut clock = Clock::new(update_every);
        while let Some(tick) = worker.next(&mut clock) {
            worker.work(tick, |cx| {
                let (timed, lookup) = env.setup.shared.cgroups.scans();
                collector.collect(cx);
                chart.update(cx, &Scans { timed, lookup });
            });
        }
    }))
}
