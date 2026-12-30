//! An in-memory storage engine and the samples the C answers were made from.

#![allow(dead_code)]

use std::sync::Arc;

use nd_base::{Seconds, SnFlags, StoragePoint};
use nd_query::{Context, Instance, MetricInput, Node, Role, Table, Tier};
use nd_storage::{Collector, Cursor, Metric, MetricGroup, Priority, Retention};
use uuid::Uuid;

/// A multiple of 600.
pub const BASE: Seconds = 1_700_000_400;
const SECONDS: Seconds = 1205;

pub struct Memory {
    update_every: u32,
    points: Arc<[StoragePoint]>,
}

struct MemoryCursor {
    points: Arc<[StoragePoint]>,
    at: usize,
    before: Seconds,
}

impl Cursor for MemoryCursor {
    fn next(&mut self) -> Option<StoragePoint> {
        let point = self.points.get(self.at).copied()?;
        if point.start_time >= self.before {
            return None;
        }
        self.at += 1;
        Some(point)
    }

    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.before
    }
}

impl Metric for Memory {
    fn id(&self) -> Uuid {
        Uuid::nil()
    }

    fn retention(&self) -> Option<Retention> {
        Some(Retention {
            first: self.points.first()?.end_time,
            last: self.points.last()?.end_time,
        })
    }

    fn update_every(&self) -> u32 {
        self.update_every
    }

    fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        unreachable!("queries do not collect")
    }

    fn query(&self, after: Seconds, before: Seconds, _: Priority) -> Box<dyn Cursor> {
        Box::new(MemoryCursor {
            points: self.points.clone(),
            at: self.points.partition_point(|p| p.end_time < after),
            before,
        })
    }

    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

/// One collected sample: time, value (`None` is a gap), anomalous, reset.
pub type Collected = (Seconds, Option<f64>, bool, bool);

pub fn memory(update_every: u32, points: Vec<StoragePoint>) -> Arc<dyn Metric> {
    Arc::new(Memory {
        update_every,
        points: points.into(),
    })
}

pub fn point(
    start: Seconds,
    end: Seconds,
    value: Option<f64>,
    anomalous: bool,
    reset: bool,
) -> StoragePoint {
    let flags = if reset { SnFlags::RESET } else { SnFlags::NONE };
    let mut point = StoragePoint {
        start_time: start,
        end_time: end,
        anomaly_count: u32::from(anomalous),
        flags,
        ..StoragePoint::GAP
    };
    if let Some(v) = value {
        (point.sum, point.min, point.max) = (v, v, v);
    }
    point
}

pub fn tier0(update_every: u32, samples: &[Collected]) -> Vec<StoragePoint> {
    let ue = Seconds::from(update_every);
    samples
        .iter()
        .map(|&(t, v, anomalous, reset)| point(t - ue, t, v, anomalous, reset))
        .collect()
}

/// Buckets of `width` seconds up to `published`, as a higher tier keeps them: it has no reset flags.
pub fn rollup(width: u32, samples: &[Collected], published: Seconds) -> Vec<StoragePoint> {
    let width = Seconds::from(width);
    let mut out: Vec<StoragePoint> = Vec::new();
    for &(t, value, anomalous, _) in samples {
        let end = (t + width - 1) / width * width;
        if end > published {
            break;
        }
        if out.last().is_none_or(|p| p.end_time != end) {
            out.push(StoragePoint {
                start_time: end - width,
                end_time: end,
                ..StoragePoint::GAP
            });
        }
        let Some(p) = out.last_mut() else { continue };
        let Some(v) = value else { continue };
        if p.sum.is_nan() {
            (p.sum, p.min, p.max, p.count) = (v, v, v, 1);
        } else {
            p.sum += v;
            p.min = p.min.min(v);
            p.max = p.max.max(v);
            p.count += 1;
        }
        p.anomaly_count += u32::from(anomalous);
    }
    out
}

/// The three tiers of a metric: every sample, then 10 and 60 times its interval. The higher ones publish a
/// bucket some time after it is full; these ends are those the C daemon had when it was asked.
pub fn tiers(
    update_every: u32,
    samples: &[Collected],
    published: [Seconds; 2],
) -> Vec<Option<Tier>> {
    [1, 10, 60]
        .into_iter()
        .map(|factor| {
            let width = update_every * factor;
            let points = if factor == 1 {
                tier0(width, samples)
            } else {
                let published = published[usize::from(factor == 60)];
                rollup(width, samples, published)
            };
            Some(Tier {
                metric: memory(width, points),
                update_every: width,
            })
        })
        .collect()
}

fn samples(node: i64, chart: &str, dimension: &str) -> Vec<Collected> {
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
            let (value, anomalous, reset) = match dimension {
                "d1" => (Some(i % 50 + 10 * k), false, false),
                "d2" => (Some(-((i * 3 + k) % 23)), i % 13 == 0, false),
                _ => {
                    let gap = (301..=360).contains(&i) || i % 41 == 0;
                    let value = (!gap).then_some(100 + (i / 7) % 5 * 10 + k);
                    (value, (501..=520).contains(&i), i % 200 == 1)
                }
            };
            (
                BASE + i,
                value.map(|v| v as f64),
                anomalous && value.is_some(),
                reset && value.is_some(),
            )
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
                tiers: tiers(update_every, &samples, published),
                last_value: samples.last().and_then(|s| s.1),
            });
        }
    }
    out
}

pub fn same(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

pub fn assert_same(a: &Table, b: &Table) {
    assert_eq!(a.rows, b.rows);
    assert_eq!(a.columns.len(), b.columns.len());
    for column in 0..a.columns.len() {
        assert_eq!(a.columns[column].id, b.columns[column].id);
        assert_eq!(a.columns[column].flags, b.columns[column].flags);
        for row in 0..a.rows {
            assert!(same(a.value(row, column), b.value(row, column)));
            assert!(same(
                a.anomaly_rate(row, column),
                b.anomaly_rate(row, column)
            ));
            assert_eq!(a.flags(row, column), b.flags(row, column));
        }
    }
    assert_eq!(a.points_read, b.points_read);
    assert_eq!(a.db, b.db);
    assert_eq!(a.summary.instances.len(), b.summary.instances.len());
}
