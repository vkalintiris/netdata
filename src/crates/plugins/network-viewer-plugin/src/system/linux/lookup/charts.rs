// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts about the lookups.

use std::sync::Arc;

use nd_plugin::*;

use super::{Shared, metrics::Metrics};
use crate::functions::Sources;

pub const MODULE: ModuleDef<Arc<Sources>> = module(Start::Module(start));

const fn module<X>(start: Start<X>) -> ModuleDef<X> {
    let mut module = ModuleDef::new("network-viewer.plugin", "apps-lookup", start);
    // these charts have never named a module, and it is one of their labels
    module.module = "";
    module
}

const FAMILY: &str = "network-viewer.plugin";

macro_rules! counter {
    ($id:literal, $field:ident) => {
        dim($id).incremental(|metrics: &Metrics| metrics.$field.get().into())
    };
}

macro_rules! durations {
    ($field:ident) => {
        &[
            dim("le_1ms").incremental(|m: &Metrics| m.$field.get(0).into()),
            dim("le_5ms").incremental(|m: &Metrics| m.$field.get(1).into()),
            dim("le_10ms").incremental(|m: &Metrics| m.$field.get(2).into()),
            dim("le_50ms").incremental(|m: &Metrics| m.$field.get(3).into()),
            dim("le_100ms").incremental(|m: &Metrics| m.$field.get(4).into()),
            dim("le_500ms").incremental(|m: &Metrics| m.$field.get(5).into()),
            dim("le_1000ms").incremental(|m: &Metrics| m.$field.get(6).into()),
            dim("gt_1000ms").incremental(|m: &Metrics| m.$field.get(7).into()),
        ]
    };
}

static CHARTS: [ChartDef<Metrics>; 6] = [
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_client_requests",
        context: "netdata.collector.ipc.apps_lookup.client.requests",
        family: FAMILY,
        title: "Network Viewer APPS_LOOKUP Client Requests",
        units: "requests/s",
        priority: 140_040,
        dims: &[
            counter!("requests_sent", sent),
            counter!("requests_responded", responded),
            counter!("requests_failed", failed),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_client_cache",
        context: "netdata.collector.ipc.apps_lookup.client.cache",
        family: FAMILY,
        title: "Network Viewer APPS_LOOKUP Client Cache",
        units: "events/s",
        priority: 140_041,
        dims: &[
            counter!("cache_hits", hits),
            counter!("cache_misses_unknown", unknown),
            counter!("cache_misses_intake_dropped", dropped),
            counter!("cache_evictions_pid_reuse", reused),
            counter!("cache_evictions_lru", evicted),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_client_peer",
        context: "netdata.collector.ipc.apps_lookup.client.peer",
        family: FAMILY,
        title: "Network Viewer APPS_LOOKUP Client Peer",
        units: "events/s",
        priority: 140_042,
        dims: &[
            counter!("peer_connect_attempts", connects),
            counter!("peer_disconnects", disconnects),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_client_worker_duration",
        context: "netdata.collector.ipc.apps_lookup.client.worker_request_duration_ms",
        family: FAMILY,
        title: "Network Viewer APPS_LOOKUP Worker Request Duration",
        units: "requests/s",
        priority: 140_043,
        dims: durations!(requests),
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_client_handler_overhead",
        context: "netdata.collector.ipc.apps_lookup.client.function_handler_overhead_ms",
        family: FAMILY,
        title: "Network Viewer APPS_LOOKUP Function Handler Overhead",
        units: "calls/s",
        priority: 140_044,
        dims: durations!(calls),
        ..ChartDef::STACKED
    },
    ChartDef {
        type_id: "netdata",
        id: "collector_ipc_apps_lookup_client_intake",
        context: "netdata.collector.ipc.apps_lookup.client.intake_depth",
        family: FAMILY,
        title: "Network Viewer APPS_LOOKUP Intake Depth",
        units: "pids",
        priority: 140_045,
        dims: &[dim("intake_depth").absolute(|m: &Metrics| m.waiting.get().into())],
        ..ChartDef::LINE
    },
];

struct AboutLookups {
    lookup: Arc<Shared>,
    charts: Charts<Metrics>,
}

impl AboutLookups {
    fn new<X>(env: &Env<X>, lookup: Arc<Shared>) -> Self {
        Self {
            lookup,
            charts: env.table(&CHARTS).charts(Instance::default()),
        }
    }
}

fn start(env: &Env<Arc<Sources>>) -> Result<Box<dyn Module>, Failure> {
    let lookup = env.setup.shared.own.lookup.shared.clone();
    Ok(Box::new(AboutLookups::new(env, lookup)))
}

impl Module for AboutLookups {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        self.charts.update(cx, &self.lookup.metrics);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use nd_plugin_test::TestDaemon;

    use super::super::Lookup;
    use super::*;

    #[test]
    fn the_daemon_takes_the_charts() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().to_str().unwrap();
        let lookup = Lookup::start(run_dir, 0, 10).unwrap();
        let shared = lookup.shared.clone();
        // the start is not used: that of a plugin needs all its sources
        let definition = module::<()>(Start::Module(|_| Err(Failure::disable("unused"))));
        let mut rig = Rig::start_with(&definition, dir.path(), [], |env| {
            Ok(Box::new(AboutLookups::new(env, shared.clone())))
        })
        .unwrap();
        let daemon = TestDaemon::new();
        rig.collect().unwrap();
        for chart in &CHARTS {
            let id = format!("{}.{}", chart.type_id, chart.id);
            let known = rig.recorder.chart(&id).unwrap();
            assert_eq!(
                (&*known.plugin, &*known.module),
                ("network-viewer.plugin", "")
            );
        }

        let mut rig = Rig::start_with(&definition, dir.path(), [], |env| {
            Ok(Box::new(AboutLookups::new(env, shared)))
        })
        .unwrap()
        .with_sink(PluginSink::to(daemon.clone()));
        rig.collect().unwrap();
        lookup.shared.metrics.sent.add(3);
        rig.after(1).unwrap();
        assert_eq!(daemon.charts().len(), CHARTS.len());
        let charts = CHARTS.len() as u64;
        assert_eq!(daemon.collections(), charts * 2);
    }
}
