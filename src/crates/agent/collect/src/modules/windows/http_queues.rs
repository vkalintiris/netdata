// SPDX-License-Identifier: GPL-3.0-or-later
//! The request queues of `http.sys`, the part of Windows that receives HTTP for IIS and for other programs.

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, Value, dim};

pub(super) const MODULE: ModuleDef = windows_module::<HttpQueues>("PerflibHttpService");

static QUEUES: Object = Object {
    name: "HTTP Service Request Queues",
    counters: &[
        "CurrentQueueSize",
        "RejectedRequests",
        "ArrivalRate",
        "MaxQueueItemAge",
    ],
};

/// The age of the oldest request, which is the largest number that there is while no request waits.
fn age(queue: &Row) -> Value {
    match queue.sample("MaxQueueItemAge") {
        Some(oldest) if oldest.value == i64::MAX as u64 => Value::Is(0),
        _ => queue.scaled("MaxQueueItemAge", 10_000.0),
    }
}

static CHARTS: [ChartDef<Row>; 3] = [
    ChartDef {
        type_id: "windows",
        id: "http_service_queue_{}_current_queue_size",
        context: "windows.http_service_queue_current_queue_size",
        family: "http queue",
        title: "Current HTTP request queue size",
        units: "requests",
        priority: 25200,
        dims: &[dim("queued").absolute(|q: &Row| q.raw("CurrentQueueSize"))],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "windows",
        id: "http_service_queue_{}_request_rates",
        context: "windows.http_service_queue_request_rate",
        family: "http queue",
        title: "HTTP request queue rates",
        units: "requests/s",
        priority: 25201,
        dims: &[
            dim("rejected").incremental(|q: &Row| q.raw("RejectedRequests")),
            dim("requests").incremental(|q: &Row| q.raw("ArrivalRate")),
        ],
        ..ChartDef::LINE
    },
    ChartDef {
        type_id: "windows",
        id: "http_service_queue_{}_max_queue_item_age",
        context: "windows.http_service_queue_max_queue_item_age",
        family: "http queue",
        title: "Maximum age of an HTTP request in the queue",
        units: "seconds",
        priority: 25202,
        dims: &[dim("age").scale(1, 10_000).absolute(age)],
        ..ChartDef::LINE
    },
];

struct HttpQueues {
    query: Query,
    reader: Reader,
    table: Table<Row>,
    queues: Devices<String, Charts<Row>>,
}

impl Collector for HttpQueues {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&QUEUES]),
            reader: Reader::new(&QUEUES),
            table: env.table(&CHARTS),
            queues: Devices::default(),
        }))
    }
}

/// Windows adds up by itself in `_Total`, and lines of dashes are no queues.
fn is_queue(row: &&Row) -> bool {
    !row.is_total() && !row.name().starts_with("---")
}

impl Module for HttpQueues {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        // without the object the charts stay and get a gap
        let Some(rows) = self.reader.read(&snapshot)? else {
            return Ok(());
        };
        let table = &self.table;
        self.queues.scan(|queues| {
            for row in rows.iter().filter(is_queue) {
                let new = || {
                    let instance = Instance::new(row.name()).sanitized();
                    table.charts(instance.label("queue", row.name()))
                };
                let charts = queues.visit(row.name(), new);
                if row.is_new() {
                    charts.restart_rates();
                }
                charts.update(cx, row);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
