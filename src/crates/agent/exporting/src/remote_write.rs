// SPDX-License-Identifier: GPL-3.0-or-later
//! Prometheus remote write: a snappy compressed `WriteRequest`.

use prost::Message;

use crate::config::{DataSource, Instance};
use crate::encode::{ChartRecord, DimensionRecord, Format, HostRecord};
use crate::sanitize::{prometheus_label, prometheus_name, prometheus_units, prometheus_value};
use crate::value::{self, Window};

#[derive(Clone, PartialEq, Message)]
pub(crate) struct WriteRequest {
    #[prost(message, repeated, tag = "1")]
    pub(crate) timeseries: Vec<TimeSeries>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct TimeSeries {
    #[prost(message, repeated, tag = "1")]
    pub(crate) labels: Vec<Label>,
    #[prost(message, repeated, tag = "2")]
    pub(crate) samples: Vec<Sample>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Label {
    #[prost(string, tag = "1")]
    pub(crate) name: String,
    #[prost(string, tag = "2")]
    pub(crate) value: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Sample {
    #[prost(double, tag = "1")]
    pub(crate) value: f64,
    #[prost(int64, tag = "2")]
    pub(crate) timestamp: i64,
}

fn series(labels: &[(&str, &str)], value: f64, timestamp: i64) -> TimeSeries {
    let mut labels: Vec<Label> = labels
        .iter()
        .map(|&(name, value)| Label {
            name: name.to_string(),
            value: value.to_string(),
        })
        .collect();
    // the protocol requires sorted labels
    labels.sort_by(|a, b| a.name.cmp(&b.name));
    TimeSeries {
        labels,
        samples: vec![Sample { value, timestamp }],
    }
}

#[derive(Default)]
pub(crate) struct RemoteWrite {
    request: WriteRequest,
    instance: String,
    chart: String,
    family: String,
    context: String,
    units: String,
}

impl Format for RemoteWrite {
    fn host(&mut self, _instance: &Instance, host: &HostRecord<'_>) {
        self.instance = host.hostname.to_string();
        let mut labels = vec![
            ("__name__", "netdata_info".to_string()),
            ("application", host.info.program_name.to_string()),
            ("instance", prometheus_value(host.hostname).to_string()),
            ("version", host.info.program_version.to_string()),
        ];
        let host_labels: Vec<(String, &str)> = host
            .labels
            .iter()
            .map(|(name, value)| (prometheus_label(name), prometheus_value(value)))
            .collect();
        for (name, value) in &host_labels {
            // a receiver rejects the whole request for a repeated or empty name
            if !name.is_empty() && !value.is_empty() && !labels.iter().any(|(n, _)| n == name) {
                labels.push((name, value.to_string()));
            }
        }
        let labels: Vec<(&str, &str)> = labels.iter().map(|(n, v)| (*n, v.as_str())).collect();
        self.request
            .timeseries
            .push(series(&labels, 1.0, host.now_ms));
    }

    fn chart(&mut self, instance: &Instance, chart: &ChartRecord<'_>) {
        let info = &chart.info;
        let name = if instance.send_names && !info.name.is_empty() {
            info.name
        } else {
            info.id
        };
        self.chart = prometheus_value(name).to_string();
        self.family = prometheus_value(info.family).to_string();
        self.context = prometheus_name(info.context);
        self.units = if instance.source == DataSource::Average {
            prometheus_units(info.units, false)
        } else {
            String::new()
        };
    }

    fn dimension(
        &mut self,
        instance: &Instance,
        chart: &ChartRecord<'_>,
        dimension: &DimensionRecord<'_>,
        window: Window,
    ) -> bool {
        let latest = dimension.latest;
        if latest.collected_time == 0 || dimension.info.obsolete {
            return false;
        }
        let info = &dimension.info;
        let dimension_name = if instance.send_names && !info.name.is_empty() {
            info.name
        } else {
            info.id
        };
        let prefix = &instance.prefix;
        let context = &self.context;
        let mut label = Some(prometheus_value(dimension_name).to_string());
        let (name, value, timestamp) = if instance.source == DataSource::AsCollected {
            if ((latest.collected_time / 1_000_000) as i64) < window.after {
                return false;
            }
            let counter = matches!(
                info.algorithm,
                nd_base::Algorithm::Incremental | nd_base::Algorithm::PercentOfIncrementalRow
            );
            let suffix = if counter && chart.info.module != "prometheus" {
                "_total"
            } else {
                ""
            };
            let name = if chart.heterogeneous {
                label = None;
                format!(
                    "{prefix}_{context}_{}{suffix}",
                    prometheus_name(dimension_name)
                )
            } else {
                format!("{prefix}_{context}{suffix}")
            };
            let at = (latest.collected_time / 1000) as i64;
            (name, latest.collected.as_f64(), at)
        } else {
            let Some((value, at)) = dimension
                .metric
                .and_then(|metric| {
                    value::stored(metric, chart.info.update_every, window, instance.source)
                })
                .filter(|(value, _)| value.is_finite())
            else {
                return false;
            };
            let suffix = if instance.source == DataSource::Sum {
                "_sum"
            } else {
                "_average"
            };
            let name = format!("{prefix}_{context}{}{suffix}", self.units);
            (name, value, at * 1000)
        };

        let mut labels = vec![
            ("__name__", name.as_str()),
            ("chart", self.chart.as_str()),
            ("family", self.family.as_str()),
            ("instance", self.instance.as_str()),
        ];
        if let Some(dimension) = &label {
            labels.push(("dimension", dimension));
        }
        labels.retain(|(_, value)| !value.is_empty());
        self.request
            .timeseries
            .push(series(&labels, value, timestamp));
        true
    }

    fn variables(&mut self, instance: &Instance, variables: &[(String, f64)], now_ms: i64) -> u64 {
        for (name, value) in variables {
            let name = prometheus_name(name);
            let name = format!(
                "{}_{}",
                instance.prefix,
                crate::sanitize::prometheus_value(&name)
            );
            let labels = [("__name__", name.as_str()), ("instance", &self.instance)];
            self.request
                .timeseries
                .push(series(&labels, *value, now_ms));
        }
        variables.len() as u64
    }

    fn finish(self: Box<Self>) -> Vec<u8> {
        let raw = self.request.encode_to_vec();
        // fails only for input over 4 GiB
        snap::raw::Encoder::new()
            .compress_vec(&raw)
            .unwrap_or_else(|error| {
                tracing::error!("EXPORTING: cannot pack write request: {error}");
                Vec::new()
            })
    }
}
