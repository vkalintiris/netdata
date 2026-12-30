// SPDX-License-Identifier: GPL-3.0-or-later
//! The hooks with real charts of the model.

mod support;

use std::sync::{Arc, OnceLock};

use nd_base::{Algorithm, ChartType, DbMode};
use nd_contexts::*;
use nd_model::{
    Backfill, Chart, ChartSpec, Dimension, DimensionSpec, Hooks, HostSpec, Hosts,
    collect::{Anomalies, Now},
};
use support::{Shared, World, identity};
use uuid::Uuid;

#[derive(Default)]
struct Subsystems(OnceLock<Catalogue<Chart>>);

impl Hooks for Subsystems {
    fn known_dimension(&self, chart: &Chart, id: &str) -> Option<Uuid> {
        model::known_dimension(chart, id)
    }
    fn chart_changed(&self, chart: &Arc<Chart>) {
        model::chart_changed(chart);
    }
    fn chart_removed(&self, chart: &Arc<Chart>) {
        model::chart_removed(chart);
    }
    fn dimension_changed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>) {
        model::dimension_changed(chart, dimension);
    }
    fn dimension_removed(&self, chart: &Arc<Chart>, dimension: &Arc<Dimension>, _: bool) {
        model::dimension_removed(chart, dimension);
    }
    fn chart_replicated(&self, chart: &Arc<Chart>) {
        model::chart_replicated(chart);
    }
}

#[test]
fn charts_of_the_model() {
    let world = Arc::new(World::default());
    let hooks = Arc::new(Subsystems::default());
    let backend = Box::new(Shared(world.clone()));
    let all = hooks
        .0
        .get_or_init(|| Catalogue::new(Settings::default(), backend, 1000));
    let settings = nd_model::Settings {
        gap_when_lost: 3,
        backfill: Backfill::New,
        cleanup_obsolete_charts_after: 100,
        cleanup_orphan_hosts_after: 200,
        cleanup_ephemeral_hosts_after: 300,
    };
    let hosts = Hosts::new(settings, hooks.clone());
    let spec = HostSpec {
        machine_guid: "11111111-1111-1111-1111-111111111111",
        hostname: "here",
        registry_hostname: "",
        os: "linux",
        timezone: "UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::default(),
        mode: DbMode::Ram,
        history: 3600,
        tiers: Box::new([]),
    };
    let local = hosts.define_localhost(&spec, 1000).unwrap();
    let host = all.add_host(local.machine_guid, identity("here"), false);
    model::attach_host(&local, host.clone());

    let chart_spec = |context: &'static str, obsolete| ChartSpec {
        type_id: "a",
        id: "b",
        name: "c",
        title: "Title",
        units: "x",
        family: "f",
        context,
        plugin: "p",
        module: "m",
        priority: 77,
        update_every: 1,
        chart_type: ChartType::Area,
        obsolete,
        hidden: false,
        store_first: false,
    };
    let dimension_spec = DimensionSpec {
        id: "one",
        algorithm: Algorithm::Incremental,
        ..DimensionSpec::default()
    };
    let chart = local.define_chart(&chart_spec("a.b", false), 1000).unwrap();
    let dimension = chart.define_dimension(&dimension_spec, 1000).unwrap();
    assert_eq!(chart.last_update(), None);
    let now = Now {
        wall: 1_001_000_000,
        since_boot: 1,
    };
    chart
        .begin_points(now, 1, 1001, 1001, Anomalies::Child)
        .unwrap()
        .finish();
    assert_eq!(chart.last_update(), Some(1001));
    model::collect_sample(&dimension);
    world.sample(dimension.uuid, 1001);
    all.tick(1001, Cloud::Unclaimed);

    let summary = host.context("a.b").unwrap().summary().clone();
    assert_eq!(
        (summary.priority, summary.counts.collected_metrics),
        (77, 1)
    );
    let data = model::host_data(&local);
    assert_eq!(
        (data.contexts, data.collected_contexts, data.metrics),
        (1, 1, 1)
    );
    let open = host.open();
    let instance = open.instance("a.b", "a.b").unwrap();
    assert_eq!(&*instance.info().name, "a.c");
    let metric = instance.metric("one").unwrap();
    assert_eq!(
        (metric.uuid, metric.algorithm),
        (dimension.uuid, Algorithm::Incremental)
    );
    assert!(instance.labels().unwrap().get("_collect_plugin").is_some());

    // The context changes; then the chart goes, and its dimension comes back with its identity.
    local.define_chart(&chart_spec("a.z", false), 1002).unwrap();
    all.tick(1002, Cloud::Unclaimed);
    assert!(host.context("a.b").is_none());
    assert!(
        host.context("a.z")
            .unwrap()
            .summary()
            .span
            .unwrap()
            .collected
    );
    assert_eq!(host.charts_of("a.z").len(), 1);
    assert!(chart.remove());
    all.tick(1003, Cloud::Unclaimed);
    assert!(
        !host
            .context("a.z")
            .unwrap()
            .summary()
            .span
            .unwrap()
            .collected
    );
    assert!(instance.chart().is_none());
    assert_eq!(open.known_chart("a.z", "a.b"), Some(chart.uuid));
    let again = local.define_chart(&chart_spec("a.z", false), 1004).unwrap();
    let dimension_again = again.define_dimension(&dimension_spec, 1004).unwrap();
    assert_eq!(dimension_again.uuid, dimension.uuid);

    // A child replicates samples: no hook of samples runs, and the context has them after the next tick.
    all.tick(1005, Cloud::Unclaimed);
    world.sample(dimension.uuid, 2000);
    all.tick(1005, Cloud::Unclaimed);
    let last = || host.context("a.z").unwrap().summary().span.unwrap().last;
    assert_eq!(last(), 1001);
    let replication = again.begin_replication(now).unwrap();
    replication.finish();
    all.tick(1006, Cloud::Unclaimed);
    assert_eq!(last(), 2000);
}
