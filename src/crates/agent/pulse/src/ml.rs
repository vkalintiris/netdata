// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of machine learning, as `nd_ml::charts` describes them.

use std::{collections::HashMap, sync::Arc};

use nd_collect::{ChartSpec, DimensionSpec, HostSink, Sink};
use nd_ml::{Detection, QueueSnapshot, WorkerStats, charts};
use nd_model::{ChartFlags, Host, Hosts};

use crate::direct::Direct;

/// The names of localhost, which name the charts of every host.
struct Names {
    id: String,
    name: String,
}

struct HostCharts {
    host: Arc<Host>,
    sink: HostSink,
    charts: HashMap<&'static str, Direct>,
}

/// One for the daemon. `statistics` is `[ml] enable statistics charts`.
#[derive(Default)]
pub struct MlCharts {
    hosts: HashMap<[u8; 16], HostCharts>,
    local: HashMap<String, Direct>,
}

impl MlCharts {
    /// The charts of one host, after `nd_ml::MlHost::detect`. `localhost` is this daemon.
    pub fn host(
        &mut self,
        host: &Arc<Host>,
        localhost: &Host,
        detection: &Detection,
        update_every: u32,
        statistics: bool,
    ) {
        let names = Names {
            id: localhost.machine_guid_text.to_string(),
            name: localhost.info().hostname.to_string(),
        };
        let key = *host.machine_guid.as_bytes();
        // a host that was removed and came back is another object
        if self
            .hosts
            .get(&key)
            .is_some_and(|known| !Arc::ptr_eq(&known.host, host))
        {
            self.hosts.remove(&key);
        }
        let known = self.hosts.entry(key).or_insert_with(|| HostCharts {
            host: host.clone(),
            sink: HostSink::new(host.clone()),
            charts: HashMap::new(),
        });
        let mut values = charts::host_values(detection);
        values.push((
            &charts::CONTEXT_ANOMALY_RATE,
            detection.contexts.iter().map(|(_, rate)| *rate).collect(),
        ));
        for (def, values) in values {
            if def.statistics && !statistics {
                continue;
            }
            let id = format!("{}_on_{}", def.id, names.id);
            let name = format!("{}_on_{}", def.id, names.name);
            let dims: Vec<&str> = if def.dimensions.is_empty() {
                detection.contexts.iter().map(|(c, _)| c.as_str()).collect()
            } else {
                def.dimensions.to_vec()
            };
            write(
                known.charts.entry(def.id).or_default(),
                &known.sink,
                def,
                (&id, &name),
                update_every,
                dims.into_iter().zip(values),
                || mark(def, host, &id),
            );
        }
    }

    /// Gives up the hosts that were removed: until then the charts keep them in memory. Call it after each round.
    pub fn forget_removed(&mut self, hosts: &Hosts) {
        self.hosts.retain(|_, known| {
            hosts
                .by_guid(&known.host.machine_guid)
                .is_some_and(|host| Arc::ptr_eq(&host, &known.host))
        });
    }

    /// The charts of the queue and of the workers, on localhost: `nd_ml::Trainer::queue` and `worker_stats`.
    pub fn training(
        &mut self,
        sink: &dyn Sink,
        queue: &QueueSnapshot,
        workers: &[WorkerStats],
        update_every: u32,
    ) {
        for (def, values) in charts::queue_values(queue) {
            self.local(sink, def, def.id.to_owned(), update_every, values);
        }
        for (worker, stats) in workers.iter().enumerate() {
            for (def, values) in charts::worker_values(stats) {
                self.local(sink, def, def.worker_id(worker), update_every, values);
            }
        }
    }

    pub(crate) fn local(
        &mut self,
        sink: &dyn Sink,
        def: &charts::ChartSpec,
        id: String,
        update_every: u32,
        values: Vec<i64>,
    ) {
        let chart = self.local.entry(id.clone()).or_default();
        let dims = def.dimensions.iter().copied().zip(values);
        write(chart, sink, def, (&id, ""), update_every, dims, || {});
    }
}

/// `stream anomaly detection charts` decides about the charts with this flag.
fn mark(def: &charts::ChartSpec, host: &Arc<Host>, id: &str) {
    if def.anomaly_detection
        && let Some(chart) = host.chart_by_id(&format!("{}.{id}", def.type_id))
    {
        chart.set_flags(ChartFlags::ANOMALY_DETECTION);
    }
}

fn write<'a>(
    chart: &mut Direct,
    sink: &dyn Sink,
    def: &charts::ChartSpec,
    (id, name): (&str, &str),
    update_every: u32,
    dims: impl Iterator<Item = (&'a str, i64)>,
    created: impl FnOnce(),
) {
    let spec = ChartSpec {
        type_id: def.type_id,
        id,
        name,
        context: def.context,
        family: def.family,
        title: def.title,
        units: def.units,
        plugin: charts::PLUGIN,
        module: def.module,
        priority: def.priority,
        kind: def.chart_type,
        update_every,
        labels: &[],
    };
    let dims = dims.map(|(id, value)| {
        let dim = DimensionSpec {
            id,
            name: "",
            algorithm: def.algorithm,
            multiplier: def.multiplier,
            divisor: def.divisor,
            hidden: false,
        };
        (dim, value)
    });
    chart.update(sink, &spec, dims, created);
}
