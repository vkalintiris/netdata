// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts and samples that the C daemon (branch sjr-health, 5e09cda807) had when its answers were recorded. A streaming
//! child pushed them to it, with dbengine, 3 tiers, tier 1 every 10 points and tier 2 every 6 of tier 1.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model_test::{Measured, tiers};
use nd_query::{Context, Instance, MetricInput, Node, Role, Tier};
use nd_storage::Metric;

/// A multiple of 600.
pub const BASE: Seconds = 1_700_000_400;
const SECONDS: Seconds = 1205;

fn samples(node: i64, chart: &str, dimension: &str) -> Vec<Measured> {
    let ue: i64 = if chart == "fx.slow" { 5 } else { 1 };
    let offset = match chart {
        "fx.b" => 3,
        "fx.slow" => 5,
        "fx.net" => 1,
        _ => 0,
    };
    let k = node * 7 + offset;
    (1..=SECONDS / ue)
        .map(|n| {
            let i = n * ue;
            let (value, is_anomalous, is_reset) = match dimension {
                "d1" => (Some(i % 50 + 10 * k), false, false),
                "d2" => (Some(-((i * 3 + k) % 23)), i % 13 == 0, false),
                _ => {
                    let gap = (301..=360).contains(&i) || i % 41 == 0;
                    let value = (!gap).then_some(100 + (i / 7) % 5 * 10 + k);
                    (value, (501..=520).contains(&i), i % 200 == 1)
                }
            };
            Measured {
                at: BASE + i,
                value: value.map(|v| v as f64),
                is_anomalous: is_anomalous && value.is_some(),
                is_reset: is_reset && value.is_some(),
            }
        })
        .collect()
}

/// The dimensions of all charts, in the order the C daemon walks them. Every one is selected.
pub fn fixture() -> Vec<MetricInput> {
    // node, chart, context, units, update_every, labels
    type Chart = (
        i64,
        &'static str,
        &'static str,
        &'static str,
        u32,
        &'static [(&'static str, &'static str)],
    );
    const CHARTS: &[Chart] = &[
        (
            0,
            "fx.a",
            "fx.cpu",
            "percentage",
            1,
            &[("role", "x"), ("disk", "sda")],
        ),
        (0, "fx.b", "fx.cpu", "percentage", 1, &[("role", "y")]),
        (0, "fx.net", "fx.net", "bytes/s", 1, &[("role", "x")]),
        (0, "fx.slow", "fx.slow", "requests/s", 5, &[]),
        (1, "fx.a", "fx.cpu", "percentage", 1, &[("role", "x")]),
    ];
    let nodes: Vec<Arc<Node>> = (0..2)
        .map(|n| {
            Arc::new(Node {
                machine_guid: format!("aaaaaaaa-0000-0000-0000-00000000000{n}"),
                hostname: format!("node{n}"),
                node_id: None,
            })
        })
        .collect();
    let mut out = Vec::new();
    for &(node, chart, context, units, update_every, labels) in CHARTS {
        let collected_by = [("_collect_plugin", "p"), ("_collect_module", "m")];
        let instance = Arc::new(Instance {
            id: chart.to_string(),
            name: chart.to_string(),
            units: units.to_string(),
            update_every,
            labels: collected_by
                .iter()
                .chain(labels)
                .map(|&(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            alerts: Vec::new(),
            node: nodes[node as usize].clone(),
            context: Arc::new(Context {
                id: context.to_string(),
                title: format!("title of {context}"),
                units: units.to_string(),
            }),
        });
        // where the coarse tiers of the C daemon ended when it was asked
        let published = match (node, chart) {
            (0, "fx.b") => [BASE + 1190, BASE + 1140],
            (0, "fx.slow") => [BASE + 1150, BASE + 900],
            _ => [BASE + 1200, BASE + 1140],
        };
        for (priority, id) in ["d1", "d2", "d3"].into_iter().enumerate() {
            let samples = samples(node, chart, id);
            out.push(MetricInput {
                instance: instance.clone(),
                id: id.into(),
                name: format!("{id}-name").into(),
                priority: priority as u32,
                stored_as_rate: false,
                role: Role::Selected,
                tiers: tiers(update_every, &samples, published)
                    .map(as_input)
                    .into(),
                last_value: samples.last().and_then(|sample| sample.value),
            });
        }
    }
    out
}

/// So many metrics, those of the fixture again and again.
pub fn many(count: usize) -> Vec<MetricInput> {
    fixture().into_iter().cycle().take(count).collect()
}

pub fn as_input(metric: Arc<dyn Metric>) -> Option<Tier> {
    Some(Tier {
        update_every: metric.update_every(),
        metric,
    })
}
