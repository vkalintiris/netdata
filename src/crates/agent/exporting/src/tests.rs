// SPDX-License-Identifier: GPL-3.0-or-later
//! The encoders against what the C daemon sent and answered for the same data.
//!
//! The files of `tests/fixtures/` were captured from a C daemon (revision 5e09cda807) that collected from a plugin with the
//! charts of [`source`], exported them to local listeners (graphite, json, opentsdb and remote write, `update every`
//! 2, `send charts matching = test.*`) and answered `/api/v1/allmetrics`. Each file is one batch, request or answer,
//! unchanged. The values that changed with time are read from the file and given to the mock as its data.

use std::sync::Arc;

use nd_base::{Algorithm, Seconds, SnFlags, StoragePoint};
use nd_storage::{Collector, Cursor, Metric, MetricGroup, Priority, Retention};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::*;

mod pull;
mod push;

pub(super) const VERSION: &str = "v2.13.0-2773-g5e09cda807";

/// A metric with the same value at every second.
pub(super) struct Constant(pub(super) f64);

pub(super) struct Points {
    next: Seconds,
    last: Seconds,
    value: f64,
}

impl Cursor for Points {
    fn next(&mut self) -> Option<StoragePoint> {
        if self.next > self.last {
            return None;
        }
        self.next += 1;
        Some(StoragePoint {
            sum: self.value,
            count: 1,
            flags: SnFlags::DEFAULT,
            ..StoragePoint::GAP
        })
    }
    fn extend_to_optimal_before(&mut self) -> Seconds {
        self.last
    }
}

impl Metric for Constant {
    fn id(&self) -> uuid::Uuid {
        uuid::Uuid::nil()
    }
    fn retention(&self) -> Option<Retention> {
        Some(Retention {
            first: 1,
            last: Seconds::MAX,
        })
    }
    fn update_every(&self) -> u32 {
        1
    }
    fn collect(&self, _: u32, _: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        unimplemented!("exporting does not collect")
    }
    fn query(&self, after: Seconds, before: Seconds, _: Priority) -> Box<dyn Cursor> {
        Box::new(Points {
            next: after,
            last: before,
            value: self.0,
        })
    }
    fn page_time_to_close(&self) -> Option<Seconds> {
        None
    }
}

#[derive(Clone)]
pub(super) struct MockDimension {
    id: &'static str,
    name: &'static str,
    algorithm: Algorithm,
    multiplier: i32,
    divisor: i32,
    collected: Collected,
    collected_time: u64,
    pub(super) stored: f64,
    pub(super) metric: Arc<Constant>,
}

#[derive(Clone)]
pub(super) struct MockChart {
    id: &'static str,
    name: &'static str,
    family: &'static str,
    context: &'static str,
    units: &'static str,
    title: &'static str,
    labels: Vec<(&'static str, &'static str)>,
    pub(super) dimensions: Vec<MockDimension>,
}

#[derive(Clone)]
pub(super) struct MockHost {
    pub(super) charts: Vec<MockChart>,
}

pub(super) struct Mock(pub(super) MockHost);

impl Source for Mock {
    type Host = MockHost;
    fn hosts(&self) -> Vec<MockHost> {
        vec![self.0.clone()]
    }
}

pub(super) fn configured<'a>(name: &'a str, value: &'a str) -> Label<'a> {
    Label {
        name,
        value,
        configured: true,
        automatic: false,
    }
}

impl Host for MockHost {
    type Chart = MockChart;
    fn info(&self) -> HostInfo<'_> {
        HostInfo {
            hostname: "test box",
            program_name: "netdata",
            program_version: VERSION,
            machine_guid: "guid",
            is_localhost: true,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        visit(configured("_is_ephemeral", "false"));
        visit(configured("place", "lab 1: a_b"));
        visit(configured("uni", "café:x"));
    }
    fn variables(&self) -> Vec<(String, f64)> {
        vec![("my_var.x".into(), 42.5)]
    }
    fn charts(&self) -> Vec<MockChart> {
        self.charts.clone()
    }
}

impl Chart for MockChart {
    type Dimension = MockDimension;
    fn info(&self) -> ChartInfo<'_> {
        ChartInfo {
            id: self.id,
            name: self.name,
            type_id: "test",
            family: self.family,
            context: self.context,
            units: self.units,
            title: self.title,
            module: "",
            update_every: 1,
            obsolete: false,
            hidden: false,
            memory_none: false,
        }
    }
    fn labels(&self, visit: &mut dyn FnMut(Label<'_>)) {
        for (name, value) in &self.labels {
            visit(configured(name, value));
        }
    }
    fn dimensions(&self) -> Vec<MockDimension> {
        self.dimensions.clone()
    }
}

impl Dimension for MockDimension {
    fn info(&self) -> DimensionInfo<'_> {
        DimensionInfo {
            id: self.id,
            name: self.name,
            algorithm: self.algorithm,
            multiplier: self.multiplier,
            divisor: self.divisor,
            float: matches!(self.collected, Collected::Float(_)),
            hidden: false,
            obsolete: false,
        }
    }
    fn latest(&self) -> Latest {
        Latest {
            collected: self.collected,
            collected_time: self.collected_time,
            stored: self.stored,
        }
    }
    fn metric(&self) -> Option<&dyn Metric> {
        Some(self.metric.as_ref())
    }
}

/// The last collected value, the time of collection in microseconds, the stored value.
pub(super) type Data = (f64, u64, f64);

/// The charts of the plugin; `data` is asked by the id of the dimension.
pub(super) fn source(data: impl Fn(&str) -> Data) -> Mock {
    use Algorithm::{Absolute, Incremental};
    let dimension = |id: &'static str, name, algorithm, multiplier, divisor| {
        let (collected, collected_time, stored) = data(id);
        MockDimension {
            id,
            name,
            algorithm,
            multiplier,
            divisor,
            collected: if id == "flt" {
                Collected::Float(collected)
            } else {
                Collected::Integer(collected as i64)
            },
            collected_time,
            stored,
            metric: Arc::new(Constant(stored)),
        }
    };
    Mock(MockHost {
        charts: vec![
            MockChart {
                id: "test.gauge",
                name: "test.my_gauge",
                family: "fam one",
                context: "test.gauges",
                units: "percentage",
                title: "A 'gauge' / title",
                labels: vec![
                    ("_hidden", "no"),
                    ("room.no", "a b:c:d"),
                    ("unicode", "café 1"),
                ],
                dimensions: vec![
                    dimension("d1", "dim one", Absolute, 1, 1),
                    dimension("d-2", "d.two", Absolute, 1, 1),
                ],
            },
            MockChart {
                id: "test.rate",
                name: "test.rate",
                family: "rates",
                context: "test.rates",
                units: "KiB/s",
                title: "A rate",
                labels: Vec::new(),
                dimensions: vec![
                    dimension("r1", "r1", Incremental, 1, 1),
                    dimension("r2", "r2", Incremental, 8, 1000),
                ],
            },
            MockChart {
                id: "test.hetero",
                name: "test.hetero",
                family: "mix",
                context: "test.hetero-context",
                units: "things",
                title: "Mixed",
                labels: Vec::new(),
                dimensions: vec![
                    dimension("abs", "abs", Absolute, 1, 1),
                    dimension("inc", "in c", Incremental, 1, 1),
                    dimension("scaled", "scaled", Absolute, 3, 2),
                    dimension("flt", "flt", Absolute, 1, 10),
                ],
            },
        ],
    })
}

/// The dimension that C names `name` (by id or by name, sanitized or not).
pub(super) fn id_of(name: &str) -> &'static str {
    match name {
        "d1" | "dim one" | "dim_one" => "d1",
        "d-2" | "d.two" => "d-2",
        "r1" => "r1",
        "r2" => "r2",
        "abs" => "abs",
        "inc" | "in c" | "in_c" => "inc",
        "scaled" => "scaled",
        "flt" => "flt",
        other => panic!("unknown dimension {other}"),
    }
}

/// The next report of a sender.
#[track_caller]
pub(crate) fn reported<T>(reports: &mut UnboundedReceiver<T>) -> impl Future<Output = T> {
    let report = nd_test::in_time_async("a report", reports.recv());
    async { report.await.expect("a sender that reports") }
}

/// A section of `exporting.conf`.
pub(crate) fn section(name: &str, options: &[(&str, &str)]) -> Section {
    Section {
        name: name.to_string(),
        options: options
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect(),
    }
}

pub(super) fn instance(connector: &str, source: &str, extra: &[(&str, &str)]) -> Instance {
    let usual = [
        ("enabled", "yes"),
        ("data source", source),
        ("send charts matching", "test.*"),
        ("update every", "2"),
    ];
    let options = [&usual[..], extra].concat();
    let config = Config::from_sections(&[section(&format!("{connector}:x"), &options)], "test box");
    config.instances.into_iter().next().expect("one instance")
}
