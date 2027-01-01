// SPDX-License-Identifier: GPL-3.0-or-later
//! ASP.NET: what `ASP.NET` counts for the machine, and `ASP.NET Applications` for each application.

use nd_collect_framework::perf::{Object, Query, Reader, Row};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Failure, Instance, Module, Table, dim};

pub(super) const MODULE: ModuleDef = windows_module::<AspNet>("PerflibASP");

static MACHINE: Object = Object {
    name: "ASP.NET",
    counters: &["Application Restarts", "Worker Process Restarts"],
};

static APPLICATIONS: Object = Object {
    name: "ASP.NET Applications",
    counters: &[
        "Anonymous Requests/Sec",
        "Compilations Total",
        "Errors During Preprocessing",
        "Errors During Compilation",
        "Errors During Execution",
        "Errors Unhandled During Execution/Sec",
        "Request Bytes In Total",
        "Request Bytes Out Total",
        "Requests Executing",
        "Requests Failed",
        "Requests Not Found",
        "Requests In Application Queue",
        "Requests Not Authorized",
        "Requests Timed Out",
        "Requests Succeeded",
        "Sessions Active",
        "Sessions Abandoned",
        "Sessions Timed Out",
        "Transactions Aborted",
        "Transactions Committed",
        "Transactions Pending",
        "Transactions/Sec",
        "Events Raised/Sec",
        "Error Events Raised/Sec",
        "Audit Success Events Raised",
        "Audit Failure Events Raised",
        "Membership Authentication Success",
        "Membership Authentication Failure",
        "Forms Authentication Success",
        "Forms Authentication Failure",
    ],
};

/// The applications added up by Windows; the Cloud adds them up itself.
const TOTAL: &str = "__Total__";

const CHART: ChartDef<Row> = ChartDef {
    type_id: "aspnet",
    ..ChartDef::LINE
};

static MACHINE_CHARTS: [ChartDef<Row>; 2] = [
    ChartDef {
        id: "application_restarts",
        context: "aspnet.application_restarts",
        family: "aspnet",
        title: "Number of times the application has been restarted.",
        units: "restarts",
        priority: 21285,
        dims: &[dim("restarts").absolute(|a: &Row| a.raw("Application Restarts"))],
        ..CHART
    },
    ChartDef {
        id: "worker_process_restarts",
        context: "aspnet.worker_process_restarts",
        family: "aspnet",
        title: "Number of times a worker process has restarted on the machine.",
        units: "restarts",
        priority: 21286,
        dims: &[dim("restarts").absolute(|a: &Row| a.raw("Worker Process Restarts"))],
        ..CHART
    },
];

static APPLICATION_CHARTS: [ChartDef<Row>; 29] = [
    ChartDef {
        id: "aspnet_app_{}_anonymous_request",
        context: "aspnet.anonymous_request",
        family: "aspnet",
        title: "Number of requests utilizing anonymous authentication.",
        units: "requests",
        priority: 21287,
        dims: &[dim("request").incremental(|a: &Row| a.raw("Anonymous Requests/Sec"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_compilation_totals",
        context: "aspnet.compilation_totals",
        family: "aspnet",
        title: "Number of source files dynamically compiled.",
        units: "compilations",
        priority: 21288,
        dims: &[dim("compilation").incremental(|a: &Row| a.raw("Compilations Total"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_errors_during_preprocessing",
        context: "aspnet.errors_during_preprocessing",
        family: "aspnet",
        title: "Errors During Preprocessing.",
        units: "errors",
        priority: 21289,
        dims: &[dim("preprocessing").absolute(|a: &Row| a.raw("Errors During Preprocessing"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_errors_during_compilation",
        context: "aspnet.errors_during_compilation",
        family: "aspnet",
        title: "Errors During Compilation.",
        units: "errors",
        priority: 21290,
        dims: &[dim("compilation").incremental(|a: &Row| a.raw("Errors During Compilation"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_errors_during_execution",
        context: "aspnet.errors_during_execution",
        family: "aspnet",
        title: "Errors During Execution.",
        units: "errors",
        priority: 21291,
        dims: &[dim("execution").incremental(|a: &Row| a.raw("Errors During Execution"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_errors_during_unhandled_execution",
        context: "aspnet.errors_during_unhandled_execution",
        family: "aspnet",
        title: "Errors Unhandled During Execution.",
        units: "errors",
        priority: 21292,
        dims: &[
            dim("unhandled").incremental(|a: &Row| a.raw("Errors Unhandled During Execution/Sec"))
        ],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_byte_total",
        context: "aspnet.requests_byte_total",
        family: "aspnet",
        title: "Size of responses and request.",
        units: "bytes",
        priority: 21293,
        dims: &[
            dim("in").absolute(|a: &Row| a.raw("Request Bytes In Total")),
            dim("out")
                .scale(-1, 1)
                .absolute(|a: &Row| a.raw("Request Bytes Out Total")),
        ],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_executing",
        context: "aspnet.requests_executing",
        family: "aspnet",
        title: "The number of requests currently executing.",
        units: "requests",
        priority: 21294,
        dims: &[dim("executing").absolute(|a: &Row| a.raw("Requests Executing"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_failed",
        context: "aspnet.requests_failed",
        family: "aspnet",
        title: "Number of failed requests.",
        units: "requests",
        priority: 21295,
        dims: &[dim("failed").absolute(|a: &Row| a.raw("Requests Failed"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_not_found",
        context: "aspnet.requests_not_found",
        family: "aspnet",
        title: "Requests for resources that were not found.",
        units: "requests",
        priority: 21296,
        dims: &[dim("not found").incremental(|a: &Row| a.raw("Requests Not Found"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_in_application_queue",
        context: "aspnet.requests_in_application_queue",
        family: "aspnet",
        title: "Requests in the application queue.",
        units: "requests",
        priority: 21297,
        dims: &[dim("queue").absolute(|a: &Row| a.raw("Requests In Application Queue"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_not_authorized",
        context: "aspnet.requests_not_authorized",
        family: "aspnet",
        title: "Requests that were not authorized.",
        units: "requests",
        priority: 21298,
        dims: &[dim("not_authorized").absolute(|a: &Row| a.raw("Requests Not Authorized"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_timeout",
        context: "aspnet.requests_timeout",
        family: "aspnet",
        title: "Requests that timed out.",
        units: "requests",
        priority: 21299,
        dims: &[dim("timeout").absolute(|a: &Row| a.raw("Requests Timed Out"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_requests_succeeded",
        context: "aspnet.requests_succeeded",
        family: "aspnet",
        title: "Requests that executed successfully.",
        units: "requests",
        priority: 21300,
        dims: &[dim("success").absolute(|a: &Row| a.raw("Requests Succeeded"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_sessions_active",
        context: "aspnet.sessions_active",
        family: "aspnet",
        title: "Sessions currently active.",
        units: "sessions",
        priority: 21301,
        dims: &[dim("active").absolute(|a: &Row| a.raw("Sessions Active"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_sessions_abandoned",
        context: "aspnet.sessions_abandoned",
        family: "aspnet",
        title: "Sessions explicitly abandoned.",
        units: "sessions",
        priority: 21302,
        dims: &[dim("abandoned").absolute(|a: &Row| a.raw("Sessions Abandoned"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_sessions_timed_out",
        context: "aspnet.sessions_timed_out",
        family: "aspnet",
        title: "Sessions timed out.",
        units: "sessions",
        priority: 21303,
        dims: &[dim("timed out").incremental(|a: &Row| a.raw("Sessions Timed Out"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_transactions_aborted",
        context: "aspnet.transactions_aborted",
        family: "aspnet",
        title: "Transactions Aborted",
        units: "transactions",
        priority: 21304,
        dims: &[dim("aborted").absolute(|a: &Row| a.raw("Transactions Aborted"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_transactions_committed",
        context: "aspnet.transactions_committed",
        family: "aspnet",
        title: "Transactions Committed.",
        units: "transactions",
        priority: 21305,
        dims: &[dim("committed").incremental(|a: &Row| a.raw("Transactions Committed"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_transactions_pending",
        context: "aspnet.transactions_pending",
        family: "aspnet",
        title: "Transactions Pending.",
        units: "transactions",
        priority: 21306,
        dims: &[dim("pending").absolute(|a: &Row| a.raw("Transactions Pending"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_transactions_per_sec",
        context: "aspnet.transactions_per_sec",
        family: "aspnet",
        title: "Transactions Started.",
        units: "transactions",
        priority: 21307,
        dims: &[dim("transactions").incremental(|a: &Row| a.raw("Transactions/Sec"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_events_raised_per_sec",
        context: "aspnet.events_raised_per_sec",
        family: "aspnet",
        title: "Instrumentation events.",
        units: "events",
        priority: 21308,
        dims: &[dim("raised").incremental(|a: &Row| a.raw("Events Raised/Sec"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_error_events_raised_per_sec",
        context: "aspnet.error_events_raised_per_sec",
        family: "aspnet",
        title: "Runtime error events raised.",
        units: "errors",
        priority: 21309,
        dims: &[dim("events").incremental(|a: &Row| a.raw("Error Events Raised/Sec"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_events_audit_success",
        context: "aspnet.events_audit_success",
        family: "aspnet",
        title: "Audit successes in the application.",
        units: "errors",
        priority: 21310,
        dims: &[dim("events").incremental(|a: &Row| a.raw("Audit Success Events Raised"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_events_audit_failure",
        context: "aspnet.events_audit_failure",
        family: "aspnet",
        title: "Audit Failure Events Raised",
        units: "failures",
        priority: 21311,
        dims: &[dim("audit").incremental(|a: &Row| a.raw("Audit Failure Events Raised"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_membership_auth_success",
        context: "aspnet.membership_auth_success",
        family: "aspnet",
        title: "Membership Authentication Success.",
        units: "auth",
        priority: 21312,
        dims: &[dim("success").absolute(|a: &Row| a.raw("Membership Authentication Success"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_membership_auth_failure",
        context: "aspnet.membership_auth_failure",
        family: "aspnet",
        title: "Membership Authentication Failure.",
        units: "auth",
        priority: 21313,
        dims: &[dim("failure").absolute(|a: &Row| a.raw("Membership Authentication Failure"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_form_authentication_success",
        context: "aspnet.form_authentication_success",
        family: "aspnet",
        title: "Forms Authentication Success.",
        units: "auth",
        priority: 21314,
        dims: &[dim("success").absolute(|a: &Row| a.raw("Forms Authentication Success"))],
        ..CHART
    },
    ChartDef {
        id: "aspnet_app_{}_form_authentication_failure",
        context: "aspnet.form_authentication_failure",
        family: "aspnet",
        title: "Forms Authentication Failure.",
        units: "auth",
        priority: 21315,
        dims: &[dim("failure").absolute(|a: &Row| a.raw("Forms Authentication Failure"))],
        ..CHART
    },
];

struct AspNet {
    query: Query,
    machine: Reader,
    applications: Reader,
    charts: Charts<Row>,
    table: Table<Row>,
    found: Devices<String, Charts<Row>>,
}

impl Collector for AspNet {
    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&MACHINE, &APPLICATIONS]),
            machine: Reader::new(&MACHINE),
            applications: Reader::new(&APPLICATIONS),
            charts: env.table(&MACHINE_CHARTS).charts(Instance::default()),
            table: env.table(&APPLICATION_CHARTS),
            found: Devices::default(),
        }))
    }
}

impl Module for AspNet {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        if let Some(machine) = self.machine.read(&snapshot)?.and_then(<[Row]>::first) {
            self.charts.update(cx, machine);
        }
        // without the object the charts stay and get a gap
        let Some(rows) = self.applications.read(&snapshot)? else {
            return Ok(());
        };
        let table = &self.table;
        self.found.scan(|found| {
            for row in rows.iter().filter(|row| row.name() != TOTAL) {
                let new = || {
                    let instance = Instance::new(row.name());
                    table.charts(instance.label("aspnet_app", row.name()))
                };
                let charts = found.visit(row.name(), new);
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
