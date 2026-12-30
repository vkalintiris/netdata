// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the exporting instances, from their reports.

use std::collections::HashMap;

use nd_base::{Algorithm, ChartType};
use nd_collect::{ChartSpec, DimensionSpec, Sink};
use nd_exporting::{CHARTS, CpuTime, Report, chart_id};

use crate::direct::Direct;

/// The chart of the work for all instances. Its title speaks of a thread; the values are the processor time of that
/// work.
const CPU: ChartSpec<'_> = ChartSpec {
    type_id: "netdata",
    id: "exporting_main_thread_cpu",
    name: "",
    context: "netdata.exporting_cpu_usage",
    family: "exporting",
    title: "Netdata Main Exporting Thread CPU Usage",
    units: "milliseconds/s",
    plugin: "exporting",
    module: "",
    priority: 130600,
    kind: ChartType::Stacked,
    update_every: 0,
    labels: &[],
};

/// One for the daemon: give it each `nd_exporting::Report`.
#[derive(Default)]
pub struct ExportingCharts {
    instances: HashMap<String, Instance>,
    main: Direct,
}

#[derive(Default)]
struct Instance {
    charts: [Direct; CHARTS.len()],
    cpu: Direct,
}

fn update_cpu(chart: &mut Direct, sink: &dyn Sink, spec: &ChartSpec<'_>, time: CpuTime) {
    let dims = [("user", time.user), ("system", time.system)].map(|(id, value)| {
        let dim = DimensionSpec {
            id,
            name: "",
            algorithm: Algorithm::Incremental,
            multiplier: 1,
            divisor: 1000,
            hidden: false,
        };
        (dim, i64::try_from(value).unwrap_or(i64::MAX))
    });
    chart.update(sink, spec, dims, || {});
}

impl ExportingCharts {
    pub fn update(&mut self, sink: &dyn Sink, report: &Report) {
        let name = report.instance.clone();
        let instance = self.instances.entry(name).or_default();
        for (def, chart) in CHARTS.iter().zip(&mut instance.charts) {
            let id = def.id(&report.instance);
            let spec = ChartSpec {
                type_id: "netdata",
                id: &id,
                name: "",
                context: def.context,
                family: "exporting",
                title: def.title,
                units: def.units,
                plugin: "exporting",
                module: "",
                priority: def.priority,
                kind: def.chart_type,
                update_every: report.update_every,
                labels: &[],
            };
            let dims = def.values(&report.stats).map(|(id, value)| {
                let dim = DimensionSpec {
                    id,
                    name: "",
                    algorithm: Algorithm::Absolute,
                    multiplier: 1,
                    divisor: def.divisor,
                    hidden: false,
                };
                (dim, i64::try_from(value).unwrap_or(i64::MAX))
            });
            chart.update(sink, &spec, dims, || {});
        }
        let spec = ChartSpec {
            id: &chart_id(&report.instance, "thread_cpu"),
            context: "netdata.exporting_instance",
            title: "Netdata Exporting Instance Thread CPU Usage",
            priority: 130640,
            update_every: report.update_every,
            ..CPU
        };
        update_cpu(&mut instance.cpu, sink, &spec, report.cpu);
    }

    /// What the work for all instances together took.
    pub fn update_main(&mut self, sink: &dyn Sink, time: CpuTime, update_every: u32) {
        let spec = ChartSpec {
            update_every,
            ..CPU
        };
        update_cpu(&mut self.main, sink, &spec, time);
    }
}
