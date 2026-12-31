// SPDX-License-Identifier: GPL-3.0-or-later

//! Four charts of the server, and two of each destination while it exists.

use nd_plugin::{self as nd, ChartDef, Cx, Device, Devices, Env, Instance, Table, Value, dim};

use crate::model::{Load, Snapshot};

const OVERVIEW: ChartDef<Snapshot> = ChartDef {
    type_id: "cups",
    family: "overview",
    ..ChartDef::STACKED
};

static SERVER: [ChartDef<Snapshot>; 4] = [
    ChartDef {
        id: "dest_state",
        context: "cups.dests_state",
        title: "Destinations by state",
        units: "dests",
        priority: 100000,
        dims: &[
            dim("idle").absolute(|s| Value::Is(s.idle)),
            dim("printing").absolute(|s| Value::Is(s.printing)),
            dim("stopped").absolute(|s| Value::Is(s.stopped)),
        ],
        ..OVERVIEW
    },
    ChartDef {
        id: "dest_option",
        context: "cups.dests_option",
        title: "Destinations by option",
        units: "dests",
        priority: 100001,
        kind: nd::ChartType::Line,
        dims: &[
            dim("total").absolute(|s| Value::Is(s.total)),
            dim("acceptingjobs").absolute(|s| Value::Is(s.accepting_jobs)),
            dim("shared").absolute(|s| Value::Is(s.shared)),
        ],
        ..OVERVIEW
    },
    ChartDef {
        id: "job_num",
        context: "cups.job_num",
        title: "Active jobs",
        units: "jobs",
        priority: 100002,
        dims: &[
            dim("pending").absolute(|s| Value::or_gap(s.all.map(|all| all.jobs.pending))),
            dim("held").absolute(|s| Value::or_gap(s.all.map(|all| all.jobs.held))),
            dim("processing").absolute(|s| Value::or_gap(s.all.map(|all| all.jobs.processing))),
        ],
        ..OVERVIEW
    },
    ChartDef {
        id: "job_size",
        context: "cups.job_size",
        title: "Active jobs size",
        units: "KB",
        priority: 100003,
        dims: &[
            dim("pending").absolute(|s| Value::or_gap(s.all.map(|all| all.kilobytes.pending))),
            dim("held").absolute(|s| Value::or_gap(s.all.map(|all| all.kilobytes.held))),
            dim("processing")
                .absolute(|s| Value::or_gap(s.all.map(|all| all.kilobytes.processing))),
        ],
        ..OVERVIEW
    },
];

const DESTINATION: ChartDef<Option<Load>> = ChartDef {
    type_id: "cups",
    family: "{}",
    ..ChartDef::STACKED
};

/// Each destination adds its serial number to these priorities.
static OF_DESTINATION: [ChartDef<Option<Load>>; 2] = [
    ChartDef {
        id: "job_num_{}",
        context: "cups.destination_job_num",
        title: "Active jobs of {}",
        units: "jobs",
        priority: 100004,
        dims: &[
            dim("pending").absolute(|l| Value::or_gap(l.map(|l| l.jobs.pending))),
            dim("held").absolute(|l| Value::or_gap(l.map(|l| l.jobs.held))),
            dim("processing").absolute(|l| Value::or_gap(l.map(|l| l.jobs.processing))),
        ],
        ..DESTINATION
    },
    ChartDef {
        id: "job_size_{}",
        context: "cups.destination_job_size",
        title: "Active jobs size of {}",
        units: "KB",
        priority: 100005,
        dims: &[
            dim("pending").absolute(|l| Value::or_gap(l.map(|l| l.kilobytes.pending))),
            dim("held").absolute(|l| Value::or_gap(l.map(|l| l.kilobytes.held))),
            dim("processing").absolute(|l| Value::or_gap(l.map(|l| l.kilobytes.processing))),
        ],
        ..DESTINATION
    },
];

struct Destination(nd::Charts<Option<Load>>);

impl Device for Destination {
    fn gone(&mut self) {
        self.0.gone();
    }
}

pub struct Charts {
    server: nd::Charts<Snapshot>,
    table: Table<Option<Load>>,
    destinations: Devices<String, Destination>,
    /// Destinations seen so far, for the order of their charts. One that comes back counts anew.
    seen: i32,
}

impl Charts {
    pub fn new<X>(env: &Env<X>) -> Self {
        Self {
            server: env.table(&SERVER).charts(Instance::default()),
            table: env.table(&OF_DESTINATION),
            destinations: Devices::default(),
            seen: 0,
        }
    }

    pub fn update(&mut self, cx: &Cx<'_>, snapshot: &Snapshot) {
        let Self {
            server,
            table,
            destinations,
            seen,
        } = self;
        // the scan cannot fail: what is not in the snapshot is gone
        let Ok(()) = destinations.scan(|scan| {
            for (name, load) in &snapshot.destinations {
                let new = || {
                    *seen = seen.saturating_add(1);
                    let instance = Instance::new(name.as_str())
                        .title(name.as_str())
                        .priority(*seen);
                    Destination(table.charts(instance))
                };
                scan.visit(name, new).0.update(cx, load);
            }
            Ok::<_, std::convert::Infallible>(())
        });
        server.update(cx, snapshot);
    }
}

#[cfg(test)]
#[path = "charts_tests.rs"]
mod tests;
