// SPDX-License-Identifier: GPL-3.0-or-later
//! What a name in an expression stands for.

use super::node::{ChartId, Node, Reading, Resolved, Status};
use super::{Alert, Engine};

/// Of several values the one whose chart has most labels in common with the chart of the alert; of these the first.
struct Best {
    of: ChartId,
    last: Option<(ChartId, usize)>,
    found: Option<(usize, Resolved)>,
}

impl Best {
    fn add(&mut self, node: &impl Node, chart: ChartId, source: &'static str, value: f64) {
        let labels = match self.last {
            Some((last, labels)) if last == chart => labels,
            _ => node.common_labels(self.of, chart),
        };
        self.last = Some((chart, labels));
        if self.found.is_none_or(|(most, _)| labels > most) {
            let resolved = Resolved {
                value,
                source,
                chart,
            };
            self.found = Some((labels, resolved));
        }
    }
}

impl Engine {
    pub(super) fn resolve(
        &self,
        alert: &Alert,
        name: &[u8],
        now: i64,
        node: &impl Node,
    ) -> Option<Resolved> {
        let chart = alert.chart;
        let resolved = |source, value| Resolved {
            value,
            source,
            chart,
        };
        let status = |source, status| Some(resolved(source, f64::from(status as i8)));
        let time = |source, time| Some(resolved(source, time as f64));
        match name {
            b"this" => return Some(resolved("current alert value", alert.value)),
            b"after" => return time("current alert query start time", alert.after),
            b"before" => return time("current alert query end time", alert.before),
            b"now" => return time("current wall-time clock timestamp", now),
            b"status" => return status("current alert status", alert.status),
            b"REMOVED" => return status("removed status constant", Status::Removed),
            b"UNINITIALIZED" => {
                return status("uninitialized status constant", Status::Uninitialized);
            }
            b"UNDEFINED" => return status("undefined status constant", Status::Undefined),
            b"CLEAR" => return status("clear status constant", Status::Clear),
            b"WARNING" => return status("warning status constant", Status::Warning),
            b"CRITICAL" => return status("critical status constant", Status::Critical),
            b"last_collected_t" => {
                return time(
                    "current instance last_collected_t",
                    node.collection(chart)?.last,
                );
            }
            b"update_every" => {
                return time(
                    "current instance update_every",
                    node.collection(chart)?.every.into(),
                );
            }
            _ => {}
        }

        let (dimension, reading, source) = if let Some(dimension) = name.strip_suffix(b"_raw") {
            (
                dimension,
                Reading::Collected,
                "last collected value of dimension",
            )
        } else if let Some(dimension) = name.strip_suffix(b"_last_collected_t") {
            (
                dimension,
                Reading::CollectedAt,
                "last collected time of dimension",
            )
        } else {
            (name, Reading::Stored, "last stored value of dimension")
        };

        if let Some(value) = node.dimension(chart, dimension, reading) {
            return Some(resolved(source, value));
        }
        if let Some(value) = node.chart_variable(chart, name) {
            return Some(resolved("chart variable", value));
        }
        if let Some(value) = node.node_variable(name) {
            return Some(resolved("host variable", value));
        }

        let mut best = Best {
            of: chart,
            last: None,
            found: None,
        };
        for place in self.of_name.get(name).into_iter().flatten() {
            if let Some(other) = &self.alerts[*place] {
                best.add(node, other.chart, "alarm value", other.value);
            }
        }
        if best.found.is_none() {
            // chart.dimension or context.dimension: each dot but the first may be the one between them
            let mut dots = dimension.iter().enumerate().filter(|(_, c)| **c == b'.');
            dots.next();
            for (dot, _) in dots.rev() {
                let (charts, dimension) = (&dimension[..dot], &dimension[dot + 1..]);
                node.charts_of(charts, &mut |chart| {
                    if let Some(value) = node.dimension(chart, dimension, reading) {
                        best.add(node, chart, source, value);
                    }
                    if let Some(value) = node.chart_variable(chart, name) {
                        best.add(node, chart, "chart variable", value);
                    }
                });
            }
        }
        best.found.map(|(_, resolved)| resolved)
    }
}
