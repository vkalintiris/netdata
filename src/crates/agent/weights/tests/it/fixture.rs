// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts and samples that the C daemon (branch sjr-health, 5e09cda807) had when its answers were recorded. A streaming
//! child pushed them to it, with dbengine, 3 tiers, tier 1 every 10 points and tier 2 every 6 of tier 1.

use std::sync::Arc;

use nd_base::Seconds;
use nd_model_test::{Measured, tiers};
use nd_query::{Context, Instance, MetricInput, Node, Role, Tier};

/// A multiple of 600.
pub const BASE: Seconds = 1_700_000_400;
const SECONDS: Seconds = 3600;

/// The value (`None` is a gap) and the anomaly bit of one sample.
fn sample(node: i64, chart: &str, dimension: &str, i: i64) -> (Option<i64>, bool) {
    let k = node * 13 + (chart.len() + dimension.len()) as i64;
    let n = (i * 7919 + i * i * 31 + k * 104_729) % 101;
    let hi = (2400..2700).contains(&i);
    let step = |by: i64| if hi { by } else { 0 };
    let (value, anomalous) = match dimension {
        "up" => (20 + n % 7 + step(if node == 0 { 60 } else { 3 }), false),
        "flat" => (5, false),
        "noisy" => (n, false),
        "zero" => (0, false),
        "wake" => (if i >= 2500 { 1 + n % 5 } else { 0 }, false),
        "down" => (-(100 + n % 11) + step(40), false),
        "a" => (50 + n % 3, (2400..2600).contains(&i) || i % 97 == 0),
        "gaps" => {
            if i % 7 == 0 || (2000..2100).contains(&i) {
                return (None, false);
            }
            (10 + n % 9 + i / 600, i % 50 == 1)
        }
        "early" => (30 + (i % 60) / 10, (1200..1500).contains(&i)),
        "x" => (200 + n % 40 - step(150), hi && i % 10 == 0),
        "y" => (i / 100, false),
        "in" => (1000 + n % 50 * if hi && node == 0 { 8 } else { 1 }, false),
        "out" => (500 + i % 300 + n % 2, false),
        other => panic!("dimension {other}"),
    };
    (Some(value), anomalous)
}

/// The dimensions of all charts, in the order the C daemon walks them: nodes, contexts, instances.
pub fn fixture() -> Vec<MetricInput> {
    // node, chart, context, units, update_every, dimensions
    type Chart = (
        i64,
        &'static str,
        &'static str,
        &'static str,
        u32,
        &'static [&'static str],
    );
    const CHARTS: &[Chart] = &[
        (
            0,
            "cw.step",
            "cw.load",
            "percentage",
            1,
            &["up", "flat", "noisy", "zero", "wake", "down"],
        ),
        (
            0,
            "cw.anom",
            "cw.load",
            "percentage",
            1,
            &["a", "gaps", "early"],
        ),
        (0, "cw.slow", "cw.slow", "requests/s", 5, &["x", "y"]),
        (0, "cw.net", "cw.net", "bytes/s", 1, &["in", "out"]),
        (
            1,
            "cw.step",
            "cw.load",
            "percentage",
            1,
            &["up", "flat", "noisy"],
        ),
        (1, "cw.net", "cw.net", "bytes/s", 1, &["in", "out"]),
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
    for &(node, chart, context, units, update_every, dimensions) in CHARTS {
        let instance = Arc::new(Instance {
            id: chart.to_string(),
            name: chart.to_string(),
            units: units.to_string(),
            update_every,
            labels: Vec::new(),
            alerts: Vec::new(),
            node: nodes[node as usize].clone(),
            context: Arc::new(Context {
                id: context.to_string(),
                title: "title".to_string(),
                units: units.to_string(),
            }),
        });
        for (priority, &id) in dimensions.iter().enumerate() {
            let ue = i64::from(update_every);
            let samples: Vec<Measured> = (1..=SECONDS / ue)
                .map(|n| {
                    let (value, is_anomalous) = sample(node, chart, id, n * ue);
                    Measured {
                        at: BASE + n * ue,
                        value: value.map(|v| v as f64),
                        is_anomalous,
                        is_reset: false,
                    }
                })
                .collect();
            out.push(MetricInput {
                instance: instance.clone(),
                id: id.into(),
                name: format!("{id}-name").into(),
                priority: priority as u32,
                stored_as_rate: false,
                role: Role::Selected,
                tiers: tiers(update_every, &samples, [BASE + SECONDS; 2])
                    .map(|metric| {
                        Some(Tier {
                            update_every: metric.update_every(),
                            metric,
                        })
                    })
                    .into(),
                last_value: samples.last().and_then(|s| s.value),
            });
        }
    }
    out
}
