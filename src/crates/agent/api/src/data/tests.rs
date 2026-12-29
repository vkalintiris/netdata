//! `testdata/answers.json` has answers of the C daemon at `5e09cda807` to queries of two charts over four seconds, with
//! the timings set to 0. The tests put the same data in a table and compare the answers.

use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Local};
use nd_base::ChartType;
use nd_http::route::ApiVersion;
use serde_json::Value;
use uuid::Uuid;

use super::result::*;
use super::*;
use crate::{Host, Params, Reply};

const FIRST_ROW: i64 = 1_798_571_463;
const DB_FIRST: i64 = 1_798_571_248;
const DB_LAST: i64 = 1_798_571_497;

struct Metric {
    chart: usize,
    id: &'static str,
    name: &'static str,
    priority: u32,
    values: [Option<f64>; 4],
    last: f64,
}

const METRICS: [Metric; 4] = [
    Metric {
        chart: 0,
        id: "x",
        name: "X",
        priority: 0,
        values: [Some(3.9), Some(5.2), Some(6.5), Some(7.8)],
        last: 2.6,
    },
    Metric {
        chart: 0,
        id: "y",
        name: "y",
        priority: 1,
        values: [Some(7.0), Some(8.0), None, Some(10.0)],
        last: 8.0,
    },
    Metric {
        chart: 1,
        id: "x",
        name: "X",
        priority: 0,
        values: [Some(0.0), Some(2.5), Some(5.0), Some(0.0)],
        last: 2.5,
    },
    Metric {
        chart: 1,
        id: "z",
        name: "z",
        priority: 1,
        values: [Some(-3.0), Some(0.0), Some(-1.0), Some(-2.0)],
        last: -1.0,
    },
];

fn stats(values: impl Iterator<Item = f64>) -> Stats {
    values.fold(Stats::default(), |mut all, v| {
        all.merge(&Stats {
            min: v,
            max: v,
            sum: v,
            count: 1,
            anomaly_count: 0,
        });
        all
    })
}

impl Metric {
    fn stored(&self) -> Stats {
        stats(self.values.iter().flatten().copied())
    }

    /// Summaries see absolute values.
    fn volume(&self) -> Stats {
        stats(self.values.iter().flatten().map(|v| v.abs()))
    }
}

fn instances() -> [Arc<Instance>; 2] {
    let node = Arc::new(Node {
        machine_guid: "4471bbcc-8981-4a77-837e-c48a5f2abaa4".into(),
        hostname: "refhost".into(),
        node_id: None,
    });
    let context = Arc::new(Context {
        id: "test.ctx".into(),
        title: "A title".into(),
        units: "units/s".into(),
    });
    [("test.a", "one"), ("test.b", "two")].map(|(id, k)| {
        let label = |key: &str, value: &str| (key.to_string(), value.to_string());
        Arc::new(Instance {
            id: id.into(),
            name: id.into(),
            units: "units/s".into(),
            update_every: 1,
            labels: vec![
                label("_collect_plugin", "fixture.plugin"),
                label("_collect_module", "[none]"),
                label("k", k),
            ],
            alerts: Vec::new(),
            node: node.clone(),
            context: context.clone(),
        })
    })
}

fn counts(n: u64) -> Counts {
    Counts {
        selected: n,
        queried: n,
        ..Counts::default()
    }
}

fn total(metrics: &[&Metric]) -> Stats {
    metrics.iter().fold(Stats::default(), |mut all, m| {
        all.merge(&m.volume());
        all
    })
}

fn summary(instances: &[Arc<Instance>; 2]) -> Summary {
    let all: Vec<_> = METRICS.iter().collect();
    let of = |wanted: &dyn Fn(&Metric) -> bool| {
        all.iter()
            .copied()
            .filter(|m| wanted(m))
            .collect::<Vec<_>>()
    };
    let node = instances[0].node.clone();
    let dimensions = [("X", 0), ("y", 1), ("z", 1)].map(|(name, priority)| {
        let metrics = of(&|m| m.name == name);
        DimensionSummary {
            name: name.into(),
            priority,
            metrics: counts(metrics.len() as u64),
            stats: total(&metrics),
        }
    });
    let value = |value: &str, metrics: &[&Metric]| LabelValueSummary {
        value: value.into(),
        metrics: counts(metrics.len() as u64),
        stats: total(metrics),
    };
    let label = |key: &str, values: Vec<LabelValueSummary>| LabelSummary {
        key: key.into(),
        metrics: counts(4),
        stats: total(&all),
        values,
    };
    let charts = [0, 1].map(|c| of(&|m| m.chart == c));
    Summary {
        nodes: vec![NodeSummary {
            node,
            instances: counts(2),
            metrics: counts(4),
            stats: total(&all),
            duration: std::time::Duration::from_micros(14),
            ..NodeSummary::default()
        }],
        contexts: vec![ContextSummary {
            context: instances[0].context.clone(),
            instances: counts(2),
            metrics: counts(4),
            stats: total(&all),
            ..ContextSummary::default()
        }],
        instances: [0, 1]
            .map(|c| InstanceSummary {
                instance: instances[c].clone(),
                node: 0,
                metrics: counts(2),
                alerts: AlertCounts::default(),
                stats: total(&charts[c]),
            })
            .to_vec(),
        dimensions: dimensions.to_vec(),
        labels: vec![
            label("_collect_plugin", vec![value("fixture.plugin", &all)]),
            label("_collect_module", vec![value("[none]", &all)]),
            label(
                "k",
                vec![value("one", &charts[0]), value("two", &charts[1])],
            ),
        ],
    }
}

/// What the engine would give: one column for each metric in v1, else one for each dimension.
fn query(request: &DataRequest) -> Table {
    let instances = instances();
    let grouped = request.group_by.is_some();
    let raw = request.options.contains(Options::RAW);
    let one_chart = request.select.instances.is_some();
    let groups: Vec<(&str, Vec<usize>)> = if !grouped {
        let charts = if one_chart { 0..2 } else { 0..4 };
        charts.map(|m| (METRICS[m].id, vec![m])).collect()
    } else if request.cardinality_limit == 2 {
        vec![("X", vec![0, 2]), ("remaining 2 dimensions", vec![1, 3])]
    } else {
        vec![("X", vec![0, 2]), ("y", vec![1]), ("z", vec![3])]
    };

    let mut cells = Vec::new();
    for row in 0..METRICS[0].values.len() {
        for (_, metrics) in &groups {
            let values: Vec<f64> = metrics
                .iter()
                .filter_map(|&m| METRICS[m].values.get(row).copied().flatten())
                .collect();
            let sum: f64 = values.iter().sum();
            let mut flags = ValueFlags::empty();
            flags.set(ValueFlags::EMPTY, values.is_empty());
            flags.set(
                ValueFlags::PARTIAL,
                !values.is_empty() && values.len() < metrics.len(),
            );
            cells.push(Cell {
                value: match values.len() {
                    0 => 0.0,
                    // the rest of a cardinality limit is a sum
                    _ if raw || groups.len() == 2 && metrics[0] == 1 => sum,
                    n => sum / n as f64,
                },
                flags,
                count: values.len() as u32,
                ..Cell::default()
            });
        }
    }

    let width = groups.len();
    let columns = groups.iter().enumerate().map(|(c, (id, metrics))| {
        let first = &METRICS[metrics[0]];
        let shown = cells
            .iter()
            .skip(c)
            .step_by(width)
            .filter(|c| !c.flags.contains(ValueFlags::EMPTY));
        let mut view = stats(shown.map(|c| c.value));
        let mut stored = Stats::default();
        metrics
            .iter()
            .for_each(|&m| stored.merge(&METRICS[m].stored()));
        if grouped && !id.starts_with("remaining") {
            // the engine counts what went into a value, except in the rest of a cardinality limit
            (view.sum, view.count) = (stored.sum, stored.count);
        }
        let keys = ["_collect_plugin", "_collect_module", "k"];
        let labels = keys.iter().enumerate().map(|(i, key)| {
            let mut values: Vec<_> = metrics
                .iter()
                .map(|&m| instances[METRICS[m].chart].labels[i].1.clone())
                .collect();
            values.dedup();
            (key.to_string(), values)
        });
        Column {
            id: id.to_string(),
            name: if grouped {
                id.to_string()
            } else {
                first.name.into()
            },
            units: "units/s".into(),
            source_units: "units/s".into(),
            priority: first.priority,
            contributors: metrics.len() as u32,
            flags: DimFlags::QUERIED | DimFlags::NONZERO,
            labels: labels.collect(),
            stored,
            view,
            source: (!grouped).then_some(metrics[0]),
        }
    });
    let columns = columns.collect();

    let window = Window {
        after: FIRST_ROW,
        before: FIRST_ROW + 3,
        points: 4,
        granularity: 1,
        update_every: 1,
        relative: false,
    };
    // `virtual-points` is what both have unless the request says otherwise
    // and `nonzero` goes away when it hides nothing
    let options = request.options.difference(Options::NONZERO) | Options::VIRTUAL_POINTS;
    let mut table = Table::new(window, options, columns, cells);
    if !grouped {
        // C takes a missing value as 0 here
        table.min = table.min.min(0.0);
    }
    table.group_by = request.group_by.clone().map(Arc::new);
    table.label_keys = ["_collect_plugin", "_collect_module", "k"]
        .map(String::from)
        .to_vec();
    table.trimming = Trimming {
        max_update_every: 2,
        expected_after: FIRST_ROW + 3,
        trimmed_after: FIRST_ROW + 3,
    };
    table.cardinality = (width == 2 && grouped).then_some(Cardinality {
        folded: 2,
        cut: 25.0,
    });
    let queries = if one_chart { 2 } else { 4 };
    let tier = TierStats {
        queries,
        points: queries * 4,
        update_every: 1,
        first: DB_FIRST,
        last: DB_LAST,
    };
    table.db = DbStats {
        first: DB_FIRST,
        last: DB_LAST,
        update_every: 1,
        tier_count: 1,
        ..DbStats::default()
    };
    table.db.tiers[0] = tier;
    table.totals = total(&METRICS.iter().collect::<Vec<_>>());
    table.summary = summary(&instances);
    table.metrics = METRICS
        .iter()
        .enumerate()
        .map(|(input, m)| MetricReport {
            input,
            flags: DimFlags::QUERIED | DimFlags::NONZERO | DimFlags::GROUPED,
            stats: m.volume(),
            column: groups
                .iter()
                .position(|(_, metrics)| metrics.contains(&input)),
        })
        .collect();
    table
}

fn ask(url: &str) -> Reply {
    let (path, query_string) = url.split_once('?').unwrap();
    let version = match path {
        "/api/v1/data" => ApiVersion::V1,
        "/api/v2/data" => ApiVersion::V2,
        _ => ApiVersion::V3,
    };
    let request = DataRequest::parse(version, &Params::new(query_string), 1).unwrap();
    let table = query(&request);
    let instances = instances();
    let metrics = METRICS.map(|m| MetricInfo {
        instance: instances[m.chart].clone(),
        id: m.id.into(),
        name: m.name.into(),
        first: DB_FIRST,
        last: DB_LAST,
        last_value: Some(m.last),
        alerts: Arc::new([]),
    });
    let host = Host {
        machine_guid: Uuid::from_u128(0x4471bbcc_8981_4a77_837e_c48a5f2abaa4),
        node_id: None,
        hostname: "refhost".into(),
        local: true,
    };
    let now = Instant::now();
    write(&Answer {
        request: &request,
        table: &table,
        metrics: &metrics,
        host: &host,
        agent: &host,
        chart: request.select.instances.as_deref(),
        chart_type: Some(ChartType::Line),
        versions: Versions {
            nodes_hard_hash: 1,
            contexts_hard_hash: 140,
            ..Versions::default()
        },
        now: DB_LAST,
        timings: Timings {
            received: now,
            prepared: now,
            executed: now,
        },
    })
}

/// Whether the two mean the same. Times that C wrote are of a machine in UTC.
fn differences(path: &str, ours: &Value, c: &Value, out: &mut Vec<String>) {
    let key = path.rsplit('/').next().unwrap_or_default();
    if key == "ms" || key.ends_with("_ms") || key == "now" {
        return;
    }
    match (ours, c) {
        (Value::Object(a), Value::Object(b)) => {
            let order = |o: &serde_json::Map<String, Value>| o.keys().cloned().collect::<Vec<_>>();
            if order(a) != order(b) {
                out.push(format!("{path}: keys {:?} | {:?}", order(a), order(b)));
            }
            for (key, a) in a {
                if let Some(b) = b.get(key) {
                    differences(&format!("{path}/{key}"), a, b, out);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                differences(&format!("{path}/{i}"), a, b, out);
            }
        }
        (Value::Number(a), Value::Number(b))
            if (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() < 2e-7 => {}
        (Value::String(a), Value::String(b)) if *a == local(b) => {}
        // C cuts it
        (Value::String(a), Value::String(b))
            if key == "id" && b.len() > 250 && a.starts_with(b) => {}
        _ if ours == c => {}
        _ => out.push(format!("{path}: {ours} | {c}")),
    }
}

/// Text of C with its times as this machine writes them.
fn local(text: &str) -> String {
    (FIRST_ROW..FIRST_ROW + 4).fold(text.to_string(), |text, t| {
        let utc = DateTime::from_timestamp(t, 0).unwrap();
        let here = utc.with_timezone(&Local);
        let js = |t: String| t.replace("(2026,12,", "(2026,11,");
        ["%Y-%m-%d %H:%M:%S", "Date(%Y,%-m,%-d,%-H,%-M,%-S)"]
            .iter()
            .fold(text, |text, format| {
                text.replace(
                    &js(utc.format(format).to_string()),
                    &js(here.format(format).to_string()),
                )
            })
    })
}

/// Without layout and timings.
fn squeezed(text: &str) -> String {
    text.lines()
        .filter(|line| !line.contains("_ms\""))
        .flat_map(str::split_whitespace)
        .collect()
}

#[test]
fn answers_mean_what_those_of_c_mean() {
    let answers: Vec<Value> = serde_json::from_str(include_str!("testdata/answers.json")).unwrap();
    let mut failed = Vec::new();
    for c in &answers {
        let request = c["request"].as_str().unwrap();
        let reply = ask(request);
        let mut out = Vec::new();
        // C says that a script is JSON when it has the wrapper, and browsers refuse to run that
        let script = c["body"].as_str().is_some_and(|b| b.starts_with("h({"));
        if !script && reply.content_type.header_value() != c["type"].as_str().unwrap() {
            out.push(format!(
                "type: {} | {}",
                reply.content_type.header_value(),
                c["type"]
            ));
        }
        let text = String::from_utf8(reply.body).unwrap();
        match (&c["body"], serde_json::from_str::<Value>(&text)) {
            // the lines of tables matter, the layout of scripts does not
            (Value::String(c), Err(_)) => {
                let c = local(c);
                let sig = |t: &str| match t.split_once("sig:'") {
                    Some((a, b)) => format!("{a}{}", b.split_once('\'').unwrap().1),
                    None => t.to_string(),
                };
                let same = if c.contains('{') {
                    squeezed(&sig(&text)) == squeezed(&sig(&c))
                } else {
                    text == c
                };
                if !same {
                    out.push(format!("{text}\n--- C\n{c}"));
                }
            }
            (c, Ok(ours)) => differences("", &ours, c, &mut out),
            (c, Err(e)) => out.push(format!("{e}: {text} | {c}")),
        }
        if !out.is_empty() {
            failed.push(format!("{request}\n  {}", out.join("\n  ")));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
