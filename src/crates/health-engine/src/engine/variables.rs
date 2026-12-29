// SPDX-License-Identifier: GPL-3.0-or-later
//! What a name in an expression stands for.

use super::node::{Chart, ChartId, Node, Reading, Resolved, Status};
use super::{Alert, Engine};

/// What a name stands for, for users.
#[derive(Debug)]
pub struct Explained {
    pub resolved: Resolved,
    /// The texts of the chart that has the value.
    pub chart: Chart,
    /// How many values there were to choose from.
    pub candidates: usize,
}

/// What an expression knows of the alert that it belongs to.
struct Asker {
    chart: ChartId,
    value: f64,
    after: i64,
    before: i64,
    status: Status,
}

/// Of several values the one whose chart has most labels in common with the chart of the alert; of these the first.
struct Best {
    of: ChartId,
    last: Option<(ChartId, usize)>,
    found: Option<(usize, Resolved)>,
}

impl Best {
    /// Returns `true` if this is the best one so far.
    fn add(&mut self, node: &impl Node, chart: ChartId, source: &'static str, value: f64) -> bool {
        let labels = match self.last {
            Some((last, labels)) if last == chart => labels,
            _ => node.common_labels(self.of, chart),
        };
        self.last = Some((chart, labels));
        let is_best = self.found.is_none_or(|(most, _)| labels > most);
        if is_best {
            let resolved = Resolved {
                value,
                source,
                chart,
            };
            self.found = Some((labels, resolved));
        }
        is_best
    }
}

impl<S> Engine<S> {
    pub(super) fn resolve(
        &self,
        alert: &Alert<S>,
        name: &[u8],
        now: i64,
        node: &impl Node,
    ) -> Option<Resolved> {
        let asker = Asker {
            chart: alert.chart,
            value: alert.value,
            after: alert.after,
            before: alert.before,
            status: alert.status,
        };
        self.look_up(&asker, name, now, node, |_, _| {})
    }

    /// What a name would stand for in the expressions of a new alert of this chart.
    pub fn explain(
        &self,
        chart: ChartId,
        name: &[u8],
        now: i64,
        node: &impl Node,
    ) -> Option<Explained> {
        let asker = Asker {
            chart,
            value: 0.0,
            after: 0,
            before: 0,
            status: Status::Uninitialized,
        };
        let mut candidates = 0;
        let mut texts = None;
        let resolved = self.look_up(&asker, name, now, node, |chart, is_best| {
            candidates += 1;
            if is_best {
                // now: the chart may be gone after its visit
                texts = Some(node.chart(chart));
            }
        })?;
        Some(Explained {
            resolved,
            chart: texts.unwrap_or_else(|| node.chart(chart)),
            candidates: candidates.max(1),
        })
    }

    /// `candidate` gets the chart of each value of several, and whether it is the best one so far.
    fn look_up(
        &self,
        asker: &Asker,
        name: &[u8],
        now: i64,
        node: &impl Node,
        mut candidate: impl FnMut(ChartId, bool),
    ) -> Option<Resolved> {
        let chart = asker.chart;
        let resolved = |source, value| Resolved {
            value,
            source,
            chart,
        };
        let status = |source, status| Some(resolved(source, f64::from(status as i8)));
        let time = |source, time| Some(resolved(source, time as f64));
        match name {
            b"this" => return Some(resolved("current alert value", asker.value)),
            b"after" => return time("current alert query start time", asker.after),
            b"before" => return time("current alert query end time", asker.before),
            b"now" => return time("current wall-time clock timestamp", now),
            b"status" => return status("current alert status", asker.status),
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
                    node.collection(chart).last,
                );
            }
            b"update_every" => {
                return time(
                    "current instance update_every",
                    node.collection(chart).every.into(),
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

        let mut add = |best: &mut Best, chart, source, value| {
            let is_best = best.add(node, chart, source, value);
            candidate(chart, is_best);
        };
        let mut best = Best {
            of: chart,
            last: None,
            found: None,
        };
        for place in self.of_name.get(name).into_iter().flatten() {
            if let Some(other) = &self.alerts[*place] {
                add(&mut best, other.chart, "alarm value", other.value);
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
                        add(&mut best, chart, source, value);
                    }
                    if let Some(value) = node.chart_variable(chart, name) {
                        add(&mut best, chart, "chart variable", value);
                    }
                });
            }
        }
        best.found.map(|(_, resolved)| resolved)
    }
}
