// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the exporting instances, from their reports.

use std::collections::HashMap;

use nd_base::Algorithm;
use nd_collect::{ChartSpec, DimensionSpec, Sink};
use nd_exporting::{CHARTS, Report};

use crate::direct::Direct;

/// One for the daemon: give it each `nd_exporting::Report`.
#[derive(Default)]
pub struct ExportingCharts {
    instances: HashMap<String, [Direct; CHARTS.len()]>,
}

impl ExportingCharts {
    pub fn update(&mut self, sink: &dyn Sink, report: &Report) {
        let charts = self.instances.entry(report.instance.clone()).or_default();
        for (def, chart) in CHARTS.iter().zip(charts) {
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
    }
}
