// SPDX-License-Identifier: GPL-3.0-or-later
//! What the self-monitoring charts of an instance show, and what the alerts of `health.d/exporting.conf` read.

use nd_base::ChartType;

use crate::cpu::CpuTime;

/// Counts since the previous report.
///
/// A metric is a value that is written in a batch. The C daemon also counts one for each host when `send variables` is
/// on, which is the default, although only remote write can send them, and one for each dimension without a value
/// (`metric_formatting()`, `variables_formatting()`); its numbers are higher for the same bytes.
///
/// Sent is what the receiver took. The C daemon does not look at the status of the reply: it counts as sent what was
/// answered with 500, and does not send it again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub buffered_metrics: u64,
    pub lost_metrics: u64,
    pub sent_metrics: u64,
    pub buffered_bytes: u64,
    pub lost_bytes: u64,
    pub sent_bytes: u64,
    pub received_bytes: u64,
    pub writes: u64,
    /// Batches dropped.
    pub discards: u64,
    /// Attempts to connect.
    pub reconnects: u64,
    pub failures: u64,
    pub reads: u64,
}

/// Made after each batch of an instance, so that the charts have a point per interval also while sending fails.
#[derive(Clone, Debug)]
pub struct Report {
    pub instance: String,
    pub update_every: u32,
    pub stats: Stats,
    /// What sending took since the start.
    pub cpu: CpuTime,
}

/// A chart of every instance, of type `netdata`, plugin `exporting` and family `exporting`. The dimensions are
/// absolute.
#[derive(Debug)]
pub struct ChartSpec {
    id_suffix: &'static str,
    pub context: &'static str,
    pub title: &'static str,
    pub units: &'static str,
    pub priority: i32,
    pub chart_type: ChartType,
    pub divisor: i32,
    pub(crate) dimensions: &'static [&'static str],
    values: fn(&Stats) -> [u64; 5],
}

/// The id of a chart of an instance without its type: `exporting_<instance>_<what>`.
pub fn chart_id(instance: &str, what: &str) -> String {
    let id = format!("exporting_{instance}_{what}");
    String::from_utf8_lossy(&nd_text::sanitize::fix_chart_name(id)).into_owned()
}

impl ChartSpec {
    pub fn id(&self, instance: &str) -> String {
        chart_id(instance, self.id_suffix)
    }

    /// The dimensions with their values.
    pub fn values<'a>(&'a self, stats: &Stats) -> impl Iterator<Item = (&'static str, u64)> + 'a {
        self.dimensions.iter().copied().zip((self.values)(stats))
    }
}

pub const CHARTS: [ChartSpec; 3] = [
    ChartSpec {
        id_suffix: "metrics",
        context: "netdata.exporting_buffer",
        title: "Netdata Buffered Metrics",
        units: "metrics",
        priority: 130610,
        chart_type: ChartType::Line,
        divisor: 1,
        dimensions: &["buffered", "lost", "sent"],
        values: |s| [s.buffered_metrics, s.lost_metrics, s.sent_metrics, 0, 0],
    },
    ChartSpec {
        id_suffix: "bytes",
        context: "netdata.exporting_data_size",
        title: "Netdata Exporting Data Size",
        units: "KiB",
        priority: 130620,
        chart_type: ChartType::Area,
        divisor: 1024,
        dimensions: &["buffered", "lost", "sent", "received"],
        values: |s| {
            [
                s.buffered_bytes,
                s.lost_bytes,
                s.sent_bytes,
                s.received_bytes,
                0,
            ]
        },
    },
    ChartSpec {
        id_suffix: "ops",
        context: "netdata.exporting_operations",
        title: "Netdata Exporting Operations",
        units: "operations",
        priority: 130630,
        chart_type: ChartType::Line,
        divisor: 1,
        dimensions: &["write", "discard", "reconnect", "failure", "read"],
        values: |s| [s.writes, s.discards, s.reconnects, s.failures, s.reads],
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_charts_of_an_instance_are_those_of_c() {
        let stats = Stats {
            sent_bytes: 7,
            received_bytes: 3,
            ..Stats::default()
        };
        // the ids, contexts and dimensions of send_internal_metrics()
        let ids: Vec<String> = CHARTS.iter().map(|c| c.id("my instance")).collect();
        assert_eq!(
            ids,
            [
                "exporting_my_instance_metrics",
                "exporting_my_instance_bytes",
                "exporting_my_instance_ops"
            ]
        );
        let data: Vec<_> = CHARTS.iter().flat_map(|c| c.values(&stats)).collect();
        assert!(data.contains(&("sent", 7)) && data.contains(&("received", 3)));
        assert_eq!(data.len(), 12);
    }
}
