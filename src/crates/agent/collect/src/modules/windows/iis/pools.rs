// SPDX-License-Identifier: GPL-3.0-or-later
//! The application pools: an instance of `APP_POOL_WAS` for each.

use nd_collect_framework::perf::{Object, Row};

use nd_collect_framework::ChartType;

use crate::{ChartDef, Dim, Value, dim};

pub(super) static POOLS: Object = Object {
    name: "APP_POOL_WAS",
    counters: &[
        "Current Worker Processes",
        "Maximum Worker Processes",
        "Total Worker Processes Created",
        "Recent Worker Process Failures",
        "Total Worker Process Failures",
        "Total Worker Process Ping Failures",
        "Total Worker Process Startup Failures",
        "Total Worker Process Shutdown Failures",
        "Total Application Pool Recycles",
        "Total Application Pool Uptime",
        "Current Application Pool Uptime",
        "Time Since Last Worker Process Failure",
        "Current Application Pool State",
    ],
};

/// Units of 100 ns from 1601, where the clock of Windows begins, to 1970.
const TO_1970: u64 = 116_444_736_000_000_000;

pub(super) struct Pool {
    pub row: Row,
    /// Microseconds since 1970.
    pub now: u64,
}

impl Pool {
    fn is_in_state(&self, state: u64) -> Value {
        let now = self.row.sample("Current Application Pool State");
        Value::or_gap(now.map(|s| s.value == state))
    }

    /// The counter is the time when something happened, by the clock of the machine and not by that of the object, as
    /// its type would say. Zero: it never did, which is a gap.
    fn seconds_since(&self, counter: &str) -> Value {
        let now = self.now.saturating_mul(10).saturating_add(TO_1970);
        let since = self.row.sample(counter).filter(|at| at.value != 0);
        let ticks = since.and_then(|at| now.checked_sub(at.value));
        // the dimension divides by 10,000, and a second has 10,000,000 of these units
        Value::or_gap(ticks.map(|ticks| ticks / 1000))
    }
}

#[allow(clippy::too_many_arguments)]
const fn chart(
    id: &'static str,
    context: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    kind: ChartType,
    dims: &'static [Dim<Pool>],
) -> ChartDef<Pool> {
    ChartDef {
        type_id: "iis",
        id,
        context,
        family,
        title,
        units,
        priority,
        kind,
        dims,
        ..ChartDef::LINE
    }
}

pub(super) static POOL_CHARTS: [ChartDef<Pool>; 10] = [
    chart(
        "application_pool_{}_current_state",
        "iis.application_pool_current_status",
        "app pool status",
        "IIS App Pool current status",
        "status",
        21012,
        ChartType::Line,
        &[
            dim("uninitialized").absolute(|p: &Pool| p.is_in_state(1)),
            dim("initialized").absolute(|p: &Pool| p.is_in_state(2)),
            dim("running").absolute(|p: &Pool| p.is_in_state(3)),
            dim("disabling").absolute(|p: &Pool| p.is_in_state(4)),
            dim("disabled").absolute(|p: &Pool| p.is_in_state(5)),
            dim("shutdown_pending").absolute(|p: &Pool| p.is_in_state(6)),
            dim("delete_pending").absolute(|p: &Pool| p.is_in_state(7)),
        ],
    ),
    chart(
        "application_pool_{}_current_worker_processes",
        "iis.application_pool_current_worker_processes",
        "app pool worker processes",
        "IIS App Pool worker processes currently running",
        "processes",
        21013,
        ChartType::Line,
        &[dim("running").absolute(|p: &Pool| p.row.raw("Current Worker Processes"))],
    ),
    chart(
        "application_pool_{}_maximum_worker_processes",
        "iis.application_pool_maximum_worker_processes",
        "app pool worker processes",
        "IIS App Pool maximum created worker processes",
        "processes",
        21014,
        ChartType::Line,
        &[dim("created").absolute(|p: &Pool| p.row.raw("Maximum Worker Processes"))],
    ),
    chart(
        "application_pool_{}_worker_processes_created",
        "iis.application_pool_worker_processes_created",
        "app pool worker processes",
        "IIS App Pool worker processes created",
        "processes/s",
        21017,
        ChartType::Line,
        &[dim("created").incremental(|p: &Pool| p.row.raw("Total Worker Processes Created"))],
    ),
    chart(
        "application_pool_{}_recent_worker_process_failures",
        "iis.application_pool_recent_worker_process_failures",
        "app pool failures",
        "IIS App Pool worker process failures during the rapid-fail protection interval",
        "failures",
        21015,
        ChartType::Line,
        &[dim("failures").absolute(|p: &Pool| p.row.raw("Recent Worker Process Failures"))],
    ),
    chart(
        "application_pool_{}_worker_process_failures",
        "iis.application_pool_worker_process_failures",
        "app pool failures",
        "IIS App Pool worker process failures",
        "failures/s",
        21018,
        ChartType::Line,
        &[
            dim("crash").incremental(|p: &Pool| p.row.raw("Total Worker Process Failures")),
            dim("ping").incremental(|p: &Pool| p.row.raw("Total Worker Process Ping Failures")),
            dim("startup")
                .incremental(|p: &Pool| p.row.raw("Total Worker Process Startup Failures")),
            dim("shutdown")
                .incremental(|p: &Pool| p.row.raw("Total Worker Process Shutdown Failures")),
        ],
    ),
    chart(
        "application_pool_{}_recycles",
        "iis.application_pool_recycles",
        "app pool recycles",
        "IIS App Pool recycles",
        "recycles/s",
        21016,
        ChartType::Line,
        &[dim("recycles").incremental(|p: &Pool| p.row.raw("Total Application Pool Recycles"))],
    ),
    chart(
        "application_pool_{}_uptime",
        "iis.application_pool_uptime",
        "app pool uptime",
        "IIS App Pool uptime",
        "seconds",
        21022,
        ChartType::Line,
        &[dim("uptime")
            .scale(1, 10000)
            .absolute(|p: &Pool| p.seconds_since("Total Application Pool Uptime"))],
    ),
    chart(
        "application_pool_{}_current_uptime",
        "iis.application_pool_current_uptime",
        "app pool uptime",
        "IIS App Pool current uptime",
        "seconds",
        25400,
        ChartType::Line,
        &[dim("uptime")
            .scale(1, 10000)
            .absolute(|p: &Pool| p.seconds_since("Current Application Pool Uptime"))],
    ),
    chart(
        "application_pool_{}_time_since_failure",
        "iis.application_pool_time_since_last_worker_process_failure",
        "app pool worker process",
        "Time since the last IIS worker process failure",
        "seconds",
        25401,
        ChartType::Line,
        &[dim("seconds")
            .scale(1, 10000)
            .absolute(|p: &Pool| p.seconds_since("Time Since Last Worker Process Failure"))],
    ),
];
