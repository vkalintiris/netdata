// SPDX-License-Identifier: GPL-3.0-or-later
//! The application pools: an instance of `APP_POOL_WAS` for each.

use nd_collect_framework::perf::{Object, Row};

use crate::{ChartDef, Value, dim};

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
pub(super) const TO_1970: u64 = 116_444_736_000_000_000;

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

const CHART: ChartDef<Pool> = ChartDef {
    type_id: "iis",
    ..ChartDef::LINE
};

pub(super) static POOL_CHARTS: [ChartDef<Pool>; 10] = [
    ChartDef {
        id: "application_pool_{}_current_state",
        context: "iis.application_pool_current_status",
        family: "app pool status",
        title: "IIS App Pool current status",
        units: "status",
        priority: 21012,
        dims: &[
            dim("uninitialized").absolute(|p: &Pool| p.is_in_state(1)),
            dim("initialized").absolute(|p: &Pool| p.is_in_state(2)),
            dim("running").absolute(|p: &Pool| p.is_in_state(3)),
            dim("disabling").absolute(|p: &Pool| p.is_in_state(4)),
            dim("disabled").absolute(|p: &Pool| p.is_in_state(5)),
            dim("shutdown_pending").absolute(|p: &Pool| p.is_in_state(6)),
            dim("delete_pending").absolute(|p: &Pool| p.is_in_state(7)),
        ],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_current_worker_processes",
        context: "iis.application_pool_current_worker_processes",
        family: "app pool worker processes",
        title: "IIS App Pool worker processes currently running",
        units: "processes",
        priority: 21013,
        dims: &[dim("running").absolute(|p: &Pool| p.row.raw("Current Worker Processes"))],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_maximum_worker_processes",
        context: "iis.application_pool_maximum_worker_processes",
        family: "app pool worker processes",
        title: "IIS App Pool maximum created worker processes",
        units: "processes",
        priority: 21014,
        dims: &[dim("created").absolute(|p: &Pool| p.row.raw("Maximum Worker Processes"))],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_worker_processes_created",
        context: "iis.application_pool_worker_processes_created",
        family: "app pool worker processes",
        title: "IIS App Pool worker processes created",
        units: "processes/s",
        priority: 21017,
        dims: &[dim("created").incremental(|p: &Pool| p.row.raw("Total Worker Processes Created"))],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_recent_worker_process_failures",
        context: "iis.application_pool_recent_worker_process_failures",
        family: "app pool failures",
        title: "IIS App Pool worker process failures during the rapid-fail protection interval",
        units: "failures",
        priority: 21015,
        dims: &[dim("failures").absolute(|p: &Pool| p.row.raw("Recent Worker Process Failures"))],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_worker_process_failures",
        context: "iis.application_pool_worker_process_failures",
        family: "app pool failures",
        title: "IIS App Pool worker process failures",
        units: "failures/s",
        priority: 21018,
        dims: &[
            dim("crash").incremental(|p: &Pool| p.row.raw("Total Worker Process Failures")),
            dim("ping").incremental(|p: &Pool| p.row.raw("Total Worker Process Ping Failures")),
            dim("startup")
                .incremental(|p: &Pool| p.row.raw("Total Worker Process Startup Failures")),
            dim("shutdown")
                .incremental(|p: &Pool| p.row.raw("Total Worker Process Shutdown Failures")),
        ],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_recycles",
        context: "iis.application_pool_recycles",
        family: "app pool recycles",
        title: "IIS App Pool recycles",
        units: "recycles/s",
        priority: 21016,
        dims: &[
            dim("recycles").incremental(|p: &Pool| p.row.raw("Total Application Pool Recycles"))
        ],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_uptime",
        context: "iis.application_pool_uptime",
        family: "app pool uptime",
        title: "IIS App Pool uptime",
        units: "seconds",
        priority: 21022,
        dims: &[dim("uptime")
            .scale(1, 10000)
            .absolute(|p: &Pool| p.seconds_since("Total Application Pool Uptime"))],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_current_uptime",
        context: "iis.application_pool_current_uptime",
        family: "app pool uptime",
        title: "IIS App Pool current uptime",
        units: "seconds",
        priority: 25400,
        dims: &[dim("uptime")
            .scale(1, 10000)
            .absolute(|p: &Pool| p.seconds_since("Current Application Pool Uptime"))],
        ..CHART
    },
    ChartDef {
        id: "application_pool_{}_time_since_failure",
        context: "iis.application_pool_time_since_last_worker_process_failure",
        family: "app pool worker process",
        title: "Time since the last IIS worker process failure",
        units: "seconds",
        priority: 25401,
        dims: &[dim("seconds")
            .scale(1, 10000)
            .absolute(|p: &Pool| p.seconds_since("Time Since Last Worker Process Failure"))],
        ..CHART
    },
];
