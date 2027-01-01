// SPDX-License-Identifier: GPL-3.0-or-later
//! The states of all processes, and what the plugin itself does and costs.

use std::sync::atomic::Ordering::Relaxed;

use nd_plugin::{ChartDef, Charts, Cx, Env, Instance, Value, dim};

use crate::{
    accounting::Accounting,
    cgroups, files, lookup,
    own::processor_time,
    scan::States,
    system::{Known, System},
    targets::Targets,
};

static STATES: [ChartDef<States>; 1] = [ChartDef {
    type_id: "system",
    id: "processes_state",
    family: "processes",
    title: "System Processes State",
    units: "processes",
    priority: 601,
    dims: &[
        dim("running").absolute(|s| s.running.into()),
        dim("sleeping_uninterruptible").absolute(|s| s.blocked.into()),
        dim("sleeping_interruptible").absolute(|s| s.sleeping.into()),
        dim("zombie").absolute(|s| s.zombie.into()),
        dim("stopped").absolute(|s| s.stopped.into()),
    ],
    ..ChartDef::LINE
}];

/// Applications, users, groups of users, and services.
type ByFamily = [u64; 4];

#[derive(Default)]
struct Own {
    /// Microseconds.
    user: u64,
    system: u64,
    processes_read: u64,
    processes_new: u64,
    processes: u64,
    files: u64,
    links: files::LinkCounts,
    targets: u64,
    dynamic: ByFamily,
    retired: ByFamily,
    known: Option<Known>,
}

impl Own {
    /// A family that only some systems have.
    fn of_family(&self, count: u64, is_there: fn(&Known) -> bool) -> Value {
        match &self.known {
            Some(known) if is_there(known) => count.into(),
            _ => Value::Absent,
        }
    }
}

static OWN: [ChartDef<Own>; 4] = [
    ChartDef {
        type_id: "netdata",
        id: "apps_cpu",
        family: "apps.plugin",
        title: "Apps Plugin CPU",
        units: "milliseconds/s",
        priority: 140_000,
        dims: &[
            dim("user").scale(1, 1000).incremental(|s| s.user.into()),
            dim("system")
                .scale(1, 1000)
                .incremental(|s| s.system.into()),
        ],
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "netdata",
        id: "apps_sizes",
        family: "apps.plugin",
        title: "Apps Plugin Files",
        units: "files/s",
        priority: 140_001,
        dims: &[
            dim("calls").incremental(|s| s.processes_read.into()),
            dim("files").incremental(|s| s.links.links_read.into()),
            dim("filenames").incremental(|s| s.links.files_new.into()),
            dim("inode_changes").incremental(|s| s.links.inodes_changed.into()),
            dim("link_changes").incremental(|s| s.links.links_changed.into()),
            dim("pids").absolute(|s| s.processes.into()),
            dim("fds").absolute(|s| s.files.into()),
            dim("targets").absolute(|s| s.targets.into()),
            dim("new_pids")
                .named("new pids")
                .incremental(|s| s.processes_new.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "apps_targets",
        family: "apps.plugin",
        title: "Apps Plugin Dynamic Targets",
        units: "targets",
        priority: 140_002,
        dims: &[
            dim("app").absolute(|s| s.dynamic[0].into()),
            dim("user").absolute(|s| s.dynamic[1].into()),
            dim("usergroup").absolute(|s| s.of_family(s.dynamic[2], |k| k.user_groups)),
            dim("service").absolute(|s| s.of_family(s.dynamic[3], |k| k.titles)),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "apps_targets_retired",
        family: "apps.plugin",
        title: "Apps Plugin Retired Targets",
        units: "targets/s",
        priority: 140_003,
        dims: &[
            dim("app").incremental(|s| s.retired[0].into()),
            dim("user").incremental(|s| s.retired[1].into()),
            dim("usergroup").incremental(|s| s.of_family(s.retired[2], |k| k.user_groups)),
            dim("service").incremental(|s| s.of_family(s.retired[3], |k| k.titles)),
        ],
        ..ChartDef::LINE
    },
];

/// One dimension for each count of [`crate::ipc::Latency`].
macro_rules! latencies {
    () => {
        &[
            dim("le_1ms").incremental(|s| s.latency[0].into()),
            dim("le_5ms").incremental(|s| s.latency[1].into()),
            dim("le_10ms").incremental(|s| s.latency[2].into()),
            dim("le_50ms").incremental(|s| s.latency[3].into()),
            dim("le_100ms").incremental(|s| s.latency[4].into()),
            dim("le_500ms").incremental(|s| s.latency[5].into()),
            dim("le_1000ms").incremental(|s| s.latency[6].into()),
            dim("gt_1000ms").incremental(|s| s.latency[7].into()),
        ]
    };
}

struct Asking {
    sent: u64,
    answered: u64,
    timed_out: u64,
    failed: u64,
    connects: u64,
    disconnects: u64,
    latency: [u64; 8],
    cgroups: cgroups::AnswerCounts,
    waiting: u64,
}

static ASKING: [ChartDef<Asking>; 5] = [
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_cgroups_lookup_client_requests",
        context: "netdata.collector.ipc.cgroups_lookup.client.requests",
        family: "apps.plugin",
        title: "Apps Plugin CGROUPS_LOOKUP Client Requests",
        units: "requests/s",
        priority: 140_020,
        dims: &[
            dim("requests_sent").incremental(|s| s.sent.into()),
            dim("requests_responded").incremental(|s| s.answered.into()),
            dim("requests_timeout").incremental(|s| s.timed_out.into()),
            dim("requests_error").incremental(|s| s.failed.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_cgroups_lookup_client_cache",
        context: "netdata.collector.ipc.cgroups_lookup.client.cache",
        family: "apps.plugin",
        title: "Apps Plugin CGROUPS_LOOKUP Client Cache",
        units: "events/s",
        priority: 140_021,
        dims: &[
            dim("cache_hits").incremental(|s| s.cgroups.known.into()),
            dim("cache_misses_retry").incremental(|s| s.cgroups.later.into()),
            dim("cache_misses_permanent").incremental(|s| s.cgroups.never.into()),
            dim("cache_evictions").incremental(|s| s.cgroups.forgotten.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_cgroups_lookup_client_peer",
        context: "netdata.collector.ipc.cgroups_lookup.client.peer",
        family: "apps.plugin",
        title: "Apps Plugin CGROUPS_LOOKUP Client Peer",
        units: "events/s",
        priority: 140_022,
        dims: &[
            dim("peer_connect_attempts").incremental(|s| s.connects.into()),
            dim("peer_disconnects").incremental(|s| s.disconnects.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_cgroups_lookup_client_duration",
        context: "netdata.collector.ipc.cgroups_lookup.client.request_duration_ms",
        family: "apps.plugin",
        title: "Apps Plugin CGROUPS_LOOKUP Client Request Duration",
        units: "requests/s",
        priority: 140_023,
        dims: latencies!(),
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_cgroups_lookup_client_queue",
        context: "netdata.collector.ipc.cgroups_lookup.client.queue_depth",
        family: "apps.plugin",
        title: "Apps Plugin CGROUPS_LOOKUP Client Queue Depth",
        units: "paths",
        priority: 140_024,
        dims: &[dim("queue_depth").absolute(|s| s.waiting.into())],
        ..ChartDef::LINE
    },
];

struct Serving {
    answered: u64,
    failed: u64,
    latency: [u64; 8],
}

static SERVING: [ChartDef<Serving>; 2] = [
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_server_requests",
        context: "netdata.collector.ipc.apps_lookup.server.requests",
        family: "apps.plugin",
        title: "Apps Plugin APPS_LOOKUP Server Requests",
        units: "requests/s",
        priority: 140_030,
        dims: &[
            dim("requests_responded").incremental(|s| s.answered.into()),
            dim("requests_error").incremental(|s| s.failed.into()),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_server_duration",
        context: "netdata.collector.ipc.apps_lookup.server.request_duration_ms",
        family: "apps.plugin",
        title: "Apps Plugin APPS_LOOKUP Server Request Duration",
        units: "requests/s",
        priority: 140_031,
        dims: latencies!(),
        ..ChartDef::STACKED
    },
];

pub struct OwnCharts {
    /// None where the system does not tell them.
    states: Option<Charts<States>>,
    /// None when the user wants no charts about Netdata.
    own: Option<(Charts<Own>, Charts<Asking>, Charts<Serving>)>,
    processes_read: u64,
}

impl OwnCharts {
    pub fn new<X>(env: &Env<X>, known: Known, about_the_plugin: bool) -> Self {
        Self {
            states: known
                .states
                .then(|| env.table(&STATES).charts(Instance::default())),
            own: about_the_plugin.then(|| {
                (
                    env.table(&OWN).charts(Instance::default()),
                    env.table(&ASKING).charts(Instance::default()),
                    env.table(&SERVING).charts(Instance::default()),
                )
            }),
            processes_read: 0,
        }
    }

    pub fn update<S: System>(
        &mut self,
        cx: &Cx<'_>,
        accounting: &mut Accounting<S>,
        client: Option<&cgroups::client::Requests>,
        server: Option<&lookup::Requests>,
    ) {
        if let Some(states) = &mut self.states {
            states.update(cx, &accounting.scanner.states);
        }
        let Some((own, asking, serving)) = &mut self.own else {
            return;
        };
        let processes = accounting.scanner.table.len() as u64;
        self.processes_read += processes;
        own.update(cx, &sample(accounting, self.processes_read, processes));
        let scanner = &accounting.scanner;
        if let Some(client) = client {
            let sample = Asking {
                sent: client.sent.load(Relaxed),
                answered: client.answered.load(Relaxed),
                timed_out: client.timed_out.load(Relaxed),
                failed: client.failed.load(Relaxed),
                connects: client.connects.load(Relaxed),
                disconnects: client.disconnects.load(Relaxed),
                latency: client.latency.counts(),
                cgroups: scanner.cgroups.answers,
                waiting: scanner.cgroups.waiting() as u64,
            };
            asking.update(cx, &sample);
        }
        if let Some(server) = server {
            let sample = Serving {
                answered: server.answered.load(Relaxed),
                failed: server.failed.load(Relaxed),
                latency: server.latency.counts(),
            };
            serving.update(cx, &sample);
        }
    }
}

fn sample<S: System>(accounting: &mut Accounting<S>, processes_read: u64, processes: u64) -> Own {
    let mut own = Own {
        processes_read,
        processes,
        processes_new: accounting.scanner.started,
        targets: accounting.families.apps.targets.iter().count() as u64,
        known: Some(S::KNOWN),
        ..Own::default()
    };
    if let Some((user, system)) = processor_time() {
        (own.user, own.system) = (user, system);
    }
    if let Some(files) = &accounting.scanner.files {
        own.files = files.len() as u64;
        own.links = files.links;
    }
    let families = accounting.families.each();
    let numbers = own.dynamic.iter_mut().zip(&mut own.retired).zip(families);
    for ((dynamic, retired), targets) in numbers {
        let targets: &Targets = targets;
        *dynamic = targets.dynamic as u64;
        *retired = targets.retired;
    }
    own
}
