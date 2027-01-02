// SPDX-License-Identifier: GPL-3.0-or-later
//! What the catalogue costs: memory for each metric, and the time of what is done often.
//! `cargo run --release -p nd-contexts --example measure_contexts [charts per host] [hosts]`

use std::{
    hint::black_box,
    sync::atomic::{AtomicI64, Ordering::Relaxed},
    time::Instant,
};

use nd_base::{Algorithm, ChartType, Seconds};
use nd_contexts::*;
use nd_model::{Chart, Labels};
use nd_storage::Retention;
use uuid::Uuid;

const DIMENSIONS: u128 = 5;
const NOW: Seconds = 1_700_000_000;

/// Every host has the same number of charts, in one context for 100 of them.
struct Rows {
    charts: u128,
    first: AtomicI64,
}

fn id(host: &Uuid, chart: u128, dimension: u128) -> Uuid {
    Uuid::from_u128(host.as_u128() << 64 | chart << 8 | dimension)
}

struct Shared(std::sync::Arc<Rows>);

impl std::ops::Deref for Shared {
    type Target = Rows;
    fn deref(&self) -> &Rows {
        &self.0
    }
}

impl Backend for Shared {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(ChartRow<'_>),
    ) -> Result<(), Unreadable> {
        for chart in 0..self.charts {
            let name = format!("cgroup_{}_{chart}.usage", host.as_u128());
            row(ChartRow {
                uuid: id(host, chart, 0),
                id: &name,
                name: Some(&name),
                context: &format!("cgroup.context_{}", chart % (self.charts / 100).max(1)),
                title: "Usage of the group",
                units: "KiB/s",
                family: &format!("family {}", chart % 50),
                chart_type: ChartType::Line,
                priority: 1000,
                update_every: 1,
            });
        }
        Ok(())
    }
    fn read_dimensions(
        &self,
        host: &Uuid,
        row: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        for chart in 0..self.charts {
            let name = format!("cgroup_{}_{chart}.usage", host.as_u128());
            let context = format!("cgroup.context_{}", chart % (self.charts / 100).max(1));
            for dimension in 1..=DIMENSIONS {
                let dimension_id = format!("dimension {dimension}");
                row(DimensionRow {
                    uuid: id(host, chart, dimension),
                    chart: &name,
                    chart_uuid: id(host, chart, 0),
                    context: &context,
                    id: &dimension_id,
                    name: &dimension_id,
                    algorithm: Algorithm::Absolute,
                    hidden: false,
                    rowid: 0,
                });
            }
        }
        Ok(())
    }
    fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
        Ok(Labels::default())
    }
    fn stored(&self, _: &Uuid, _: &Uuid) -> Option<Stored> {
        Some(Stored {
            retention: Retention {
                first: self.first.load(Relaxed),
                last: NOW - 100,
            },
            in_tier0: true,
        })
    }
    fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
    fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
    fn delete_context(&self, _: &Uuid, _: &str) {}
    fn delete_metric(&self, _: &Uuid) {}
    fn send_updates(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn send_snapshot(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn host_surveyed(&self, _: &Uuid) {}
    fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
}

fn resident() -> f64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages = statm.split(' ').nth(1).and_then(|p| p.parse::<f64>().ok());
    pages.unwrap_or(0.0) * 4096.0
}

fn timed<R>(what: &str, times: u128, work: impl FnOnce() -> R) -> R {
    let start = Instant::now();
    let result = work();
    let all = start.elapsed();
    println!(
        "{what}: {all:.1?}, {:.1} ns each",
        all.as_nanos() as f64 / times as f64
    );
    result
}

fn main() {
    let argument = |n, default| {
        std::env::args()
            .nth(n)
            .and_then(|a| a.parse().ok())
            .unwrap_or(default)
    };
    let (charts, hosts): (u128, u128) = (argument(1, 20_000), argument(2, 10));
    let metrics = charts * hosts * DIMENSIONS;
    let rows = std::sync::Arc::new(Rows {
        charts,
        first: AtomicI64::new(NOW - 10_000),
    });
    let all: Catalogue<Chart> =
        Catalogue::new(Settings::default(), Box::new(Shared(rows.clone())), NOW);
    let hosts: Vec<_> = (1..=hosts)
        .map(|n| all.add_host(Uuid::from_u128(n), Identity::default(), true))
        .collect();
    println!("{metrics} metrics");

    let empty = resident();
    timed("first look at archived hosts, per metric", metrics, || {
        while all.work() {}
    });
    println!("  after it: {:.1} MB", (resident() - empty) / 1e6);
    let open: Vec<_> = timed("loading, per metric", metrics, || {
        hosts.iter().map(|host| host.open()).collect()
    });
    println!(
        "  loaded: {:.0} bytes per metric",
        (resident() - empty) / metrics as f64
    );

    let mut found = Vec::new();
    for host in &open {
        for context in host.contexts() {
            found.extend(host.instances(&context).flat_map(|i| i.metrics()));
        }
    }
    timed("first sample of each metric", metrics, || {
        found.iter().for_each(|m| m.sampled())
    });
    timed("  tick after it, per metric", metrics, || {
        all.tick(NOW + 1, Cloud::Unclaimed)
    });
    timed("next sample, all metrics", metrics, || {
        found.iter().for_each(|m| black_box(m).sampled())
    });
    if let Some(metric) = found.first() {
        timed("next sample, one metric", 100_000_000, || {
            (0..100_000_000).for_each(|_| black_box(metric).sampled())
        });
    }
    drop(found);
    timed("tick without changes", 1, || {
        all.tick(NOW + 2, Cloud::Unclaimed)
    });
    rows.first.store(NOW - 9_000, Relaxed);
    all.rotated(None);
    all.tick(NOW + 200, Cloud::Unclaimed);
    timed("check after rotation, per metric", metrics, || {
        while all.work() {}
    });

    let wanted = Selection::new(Window {
        after: NOW - 600,
        before: NOW,
    });
    let result = timed("select everything, per metric", metrics, || {
        all.select(&wanted)
    });
    drop(result);
    let mut wanted = wanted;
    wanted.contexts = nd_text::pattern::SimplePattern::from_config(
        "cgroup.context_7",
        nd_text::pattern::PrefixMode::Exact,
        true,
    );
    timed("select one context of all hosts", 1, || all.select(&wanted));
}
