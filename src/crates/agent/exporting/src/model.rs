// SPDX-License-Identifier: GPL-3.0-or-later
//! [`Source`] over the data model. A view holds the current description of its object, so strings are handed out without
//! copies.

use std::sync::Arc;

use nd_model as model;
use nd_model::{ChartFlags, DimensionFlags, LabelSource, Labels};
use nd_storage::Metric;

use crate::source::{
    Alert, Chart, ChartInfo, Collected, Dimension, DimensionInfo, Host, HostInfo, Label, Latest,
    Source,
};

/// The alerts of a host. Health is above the model, so the daemon gives them.
pub type Alerts = Arc<dyn Fn(&model::Host) -> Vec<Alert> + Send + Sync>;

/// All hosts of the daemon.
pub struct ModelSource {
    hosts: Arc<model::Hosts>,
    alerts: Alerts,
}

impl ModelSource {
    pub fn new(hosts: Arc<model::Hosts>, alerts: Alerts) -> Self {
        Self { hosts, alerts }
    }
    /// One host, for [`AllMetrics::answer`](crate::AllMetrics::answer).
    pub(crate) fn view(&self, host: Arc<model::Host>) -> HostView {
        HostView {
            info: host.info().clone(),
            host,
            alerts: self.alerts.clone(),
        }
    }
}

impl Source for ModelSource {
    type Host = HostView;
    fn hosts(&self) -> Vec<HostView> {
        let hosts = self.hosts.all().into_iter();
        hosts.map(|host| self.view(host)).collect()
    }
}

pub struct HostView {
    host: Arc<model::Host>,
    info: Arc<model::HostInfo>,
    alerts: Alerts,
}

fn visit_labels(labels: &Labels, visit: &mut dyn FnMut(Label<'_>)) {
    let found = LabelSource::AUTO | LabelSource::K8S | LabelSource::ACLK;
    for label in labels.iter() {
        visit(Label {
            name: &label.name,
            value: &label.value,
            configured: label.source.contains(LabelSource::CONFIG),
            automatic: label.source.intersects(found),
        });
    }
}

impl Host for HostView {
    type Chart = ChartView;
    fn info(&self) -> HostInfo<'_> {
        HostInfo {
            hostname: &self.info.hostname,
            program_name: &self.info.program_name,
            program_version: &self.info.program_version,
            machine_guid: &self.host.machine_guid_text,
            is_localhost: self.host.is_localhost,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        visit_labels(&self.host.labels(), visit);
    }
    fn variables(&self) -> Vec<(String, f64)> {
        let variables = self.host.variables.all().into_iter();
        variables
            .map(|(name, value)| (name.to_string(), value))
            .collect()
    }
    fn charts(&self) -> Vec<ChartView> {
        let charts = self.host.charts().into_iter();
        charts
            .map(|chart| ChartView {
                info: chart.info().clone(),
                chart,
            })
            .collect()
    }
    fn alerts(&self) -> Vec<Alert> {
        (self.alerts)(&self.host)
    }
}

pub struct ChartView {
    chart: Arc<model::Chart>,
    info: Arc<model::ChartInfo>,
}

impl Chart for ChartView {
    type Dimension = DimensionView;
    fn info(&self) -> ChartInfo<'_> {
        let id: &str = &self.chart.id;
        let flags = self.chart.flags();
        ChartInfo {
            id,
            name: &self.info.name,
            type_id: id.split_once('.').map_or(id, |(type_id, _)| type_id),
            family: &self.info.family,
            context: &self.info.context,
            units: &self.info.units,
            title: &self.info.title,
            module: &self.info.module,
            update_every: self.chart.update_every(),
            obsolete: flags.contains(ChartFlags::OBSOLETE),
            hidden: flags.contains(ChartFlags::HIDDEN),
            memory_none: self.chart.mode == nd_base::DbMode::None,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        visit_labels(&self.chart.labels(), visit);
    }
    fn dimensions(&self) -> Vec<DimensionView> {
        let dimensions = self.chart.dimensions().into_iter();
        dimensions
            .map(|dimension| DimensionView {
                info: dimension.info().clone(),
                dimension,
            })
            .collect()
    }
}

pub struct DimensionView {
    dimension: Arc<model::Dimension>,
    info: Arc<model::DimensionInfo>,
}

impl Dimension for DimensionView {
    fn info(&self) -> DimensionInfo<'_> {
        DimensionInfo {
            id: &self.dimension.id,
            name: &self.info.name,
            algorithm: self.info.algorithm,
            multiplier: self.info.multiplier,
            divisor: self.info.divisor,
            float: self.info.float,
            hidden: self.info.hidden,
            obsolete: self.dimension.flags().contains(DimensionFlags::OBSOLETE),
        }
    }
    fn latest(&self) -> Latest {
        let latest = &self.dimension.latest;
        Latest {
            collected: match latest.collected() {
                model::Collected::Integer(value) => Collected::Integer(value),
                model::Collected::Float(value) => Collected::Float(value),
            },
            collected_time: latest.collected_time(),
            stored: latest.stored(),
        }
    }
    fn metric(&self) -> Option<&dyn Metric> {
        self.dimension.metrics.first().map(AsRef::as_ref)
    }
}

#[cfg(test)]
mod tests;
