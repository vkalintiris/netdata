// SPDX-License-Identifier: GPL-3.0-or-later
//! ASP.NET: what `ASP.NET` counts for the machine, and `ASP.NET Applications` for each application.

use nd_collect_framework::{
    ChartType,
    perf::{Object, Query, Reader, Row},
};

use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Devices, Dim, Failure, Instance, Module, Table, dim};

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

#[allow(clippy::too_many_arguments)]
const fn chart(
    id: &'static str,
    context: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    kind: ChartType,
    dims: &'static [Dim<Row>],
) -> ChartDef<Row> {
    ChartDef {
        type_id: "aspnet",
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

static MACHINE_CHARTS: [ChartDef<Row>; 2] = [
    chart(
        "application_restarts",
        "aspnet.application_restarts",
        "aspnet",
        "Number of times the application has been restarted.",
        "restarts",
        21285,
        ChartType::Line,
        &[dim("restarts").absolute(|a: &Row| a.raw("Application Restarts"))],
    ),
    chart(
        "worker_process_restarts",
        "aspnet.worker_process_restarts",
        "aspnet",
        "Number of times a worker process has restarted on the machine.",
        "restarts",
        21286,
        ChartType::Line,
        &[dim("restarts").absolute(|a: &Row| a.raw("Worker Process Restarts"))],
    ),
];

static APPLICATION_CHARTS: [ChartDef<Row>; 29] = [
    chart(
        "aspnet_app_{}_anonymous_request",
        "aspnet.anonymous_request",
        "aspnet",
        "Number of requests utilizing anonymous authentication.",
        "requests",
        21287,
        ChartType::Line,
        &[dim("request").incremental(|a: &Row| a.raw("Anonymous Requests/Sec"))],
    ),
    chart(
        "aspnet_app_{}_compilation_totals",
        "aspnet.compilation_totals",
        "aspnet",
        "Number of source files dynamically compiled.",
        "compilations",
        21288,
        ChartType::Line,
        &[dim("compilation").incremental(|a: &Row| a.raw("Compilations Total"))],
    ),
    chart(
        "aspnet_app_{}_errors_during_preprocessing",
        "aspnet.errors_during_preprocessing",
        "aspnet",
        "Errors During Preprocessing.",
        "errors",
        21289,
        ChartType::Line,
        &[dim("preprocessing").absolute(|a: &Row| a.raw("Errors During Preprocessing"))],
    ),
    chart(
        "aspnet_app_{}_errors_during_compilation",
        "aspnet.errors_during_compilation",
        "aspnet",
        "Errors During Compilation.",
        "errors",
        21290,
        ChartType::Line,
        &[dim("compilation").incremental(|a: &Row| a.raw("Errors During Compilation"))],
    ),
    chart(
        "aspnet_app_{}_errors_during_execution",
        "aspnet.errors_during_execution",
        "aspnet",
        "Errors During Execution.",
        "errors",
        21291,
        ChartType::Line,
        &[dim("execution").incremental(|a: &Row| a.raw("Errors During Execution"))],
    ),
    chart(
        "aspnet_app_{}_errors_during_unhandled_execution",
        "aspnet.errors_during_unhandled_execution",
        "aspnet",
        "Errors Unhandled During Execution.",
        "errors",
        21292,
        ChartType::Line,
        &[dim("unhandled").incremental(|a: &Row| a.raw("Errors Unhandled During Execution/Sec"))],
    ),
    chart(
        "aspnet_app_{}_requests_byte_total",
        "aspnet.requests_byte_total",
        "aspnet",
        "Size of responses and request.",
        "bytes",
        21293,
        ChartType::Line,
        &[
            dim("in").absolute(|a: &Row| a.raw("Request Bytes In Total")),
            dim("out")
                .scale(-1, 1)
                .absolute(|a: &Row| a.raw("Request Bytes Out Total")),
        ],
    ),
    chart(
        "aspnet_app_{}_requests_executing",
        "aspnet.requests_executing",
        "aspnet",
        "The number of requests currently executing.",
        "requests",
        21294,
        ChartType::Line,
        &[dim("executing").absolute(|a: &Row| a.raw("Requests Executing"))],
    ),
    chart(
        "aspnet_app_{}_requests_failed",
        "aspnet.requests_failed",
        "aspnet",
        "Number of failed requests.",
        "requests",
        21295,
        ChartType::Line,
        &[dim("failed").absolute(|a: &Row| a.raw("Requests Failed"))],
    ),
    chart(
        "aspnet_app_{}_requests_not_found",
        "aspnet.requests_not_found",
        "aspnet",
        "Requests for resources that were not found.",
        "requests",
        21296,
        ChartType::Line,
        &[dim("not found").incremental(|a: &Row| a.raw("Requests Not Found"))],
    ),
    chart(
        "aspnet_app_{}_requests_in_application_queue",
        "aspnet.requests_in_application_queue",
        "aspnet",
        "Requests in the application queue.",
        "requests",
        21297,
        ChartType::Line,
        &[dim("queue").absolute(|a: &Row| a.raw("Requests In Application Queue"))],
    ),
    chart(
        "aspnet_app_{}_requests_not_authorized",
        "aspnet.requests_not_authorized",
        "aspnet",
        "Requests that were not authorized.",
        "requests",
        21298,
        ChartType::Line,
        &[dim("not_authorized").absolute(|a: &Row| a.raw("Requests Not Authorized"))],
    ),
    chart(
        "aspnet_app_{}_requests_timeout",
        "aspnet.requests_timeout",
        "aspnet",
        "Requests that timed out.",
        "requests",
        21299,
        ChartType::Line,
        &[dim("timeout").absolute(|a: &Row| a.raw("Requests Timed Out"))],
    ),
    chart(
        "aspnet_app_{}_requests_succeeded",
        "aspnet.requests_succeeded",
        "aspnet",
        "Requests that executed successfully.",
        "requests",
        21300,
        ChartType::Line,
        &[dim("success").absolute(|a: &Row| a.raw("Requests Succeeded"))],
    ),
    chart(
        "aspnet_app_{}_sessions_active",
        "aspnet.sessions_active",
        "aspnet",
        "Sessions currently active.",
        "sessions",
        21301,
        ChartType::Line,
        &[dim("active").absolute(|a: &Row| a.raw("Sessions Active"))],
    ),
    chart(
        "aspnet_app_{}_sessions_abandoned",
        "aspnet.sessions_abandoned",
        "aspnet",
        "Sessions explicitly abandoned.",
        "sessions",
        21302,
        ChartType::Line,
        &[dim("abandoned").absolute(|a: &Row| a.raw("Sessions Abandoned"))],
    ),
    chart(
        "aspnet_app_{}_sessions_timed_out",
        "aspnet.sessions_timed_out",
        "aspnet",
        "Sessions timed out.",
        "sessions",
        21303,
        ChartType::Line,
        &[dim("timed out").incremental(|a: &Row| a.raw("Sessions Timed Out"))],
    ),
    chart(
        "aspnet_app_{}_transactions_aborted",
        "aspnet.transactions_aborted",
        "aspnet",
        "Transactions Aborted",
        "transactions",
        21304,
        ChartType::Line,
        &[dim("aborted").absolute(|a: &Row| a.raw("Transactions Aborted"))],
    ),
    chart(
        "aspnet_app_{}_transactions_committed",
        "aspnet.transactions_committed",
        "aspnet",
        "Transactions Committed.",
        "transactions",
        21305,
        ChartType::Line,
        &[dim("committed").incremental(|a: &Row| a.raw("Transactions Committed"))],
    ),
    chart(
        "aspnet_app_{}_transactions_pending",
        "aspnet.transactions_pending",
        "aspnet",
        "Transactions Pending.",
        "transactions",
        21306,
        ChartType::Line,
        &[dim("pending").absolute(|a: &Row| a.raw("Transactions Pending"))],
    ),
    chart(
        "aspnet_app_{}_transactions_per_sec",
        "aspnet.transactions_per_sec",
        "aspnet",
        "Transactions Started.",
        "transactions",
        21307,
        ChartType::Line,
        &[dim("transactions").incremental(|a: &Row| a.raw("Transactions/Sec"))],
    ),
    chart(
        "aspnet_app_{}_events_raised_per_sec",
        "aspnet.events_raised_per_sec",
        "aspnet",
        "Instrumentation events.",
        "events",
        21308,
        ChartType::Line,
        &[dim("raised").incremental(|a: &Row| a.raw("Events Raised/Sec"))],
    ),
    chart(
        "aspnet_app_{}_error_events_raised_per_sec",
        "aspnet.error_events_raised_per_sec",
        "aspnet",
        "Runtime error events raised.",
        "errors",
        21309,
        ChartType::Line,
        &[dim("events").incremental(|a: &Row| a.raw("Error Events Raised/Sec"))],
    ),
    chart(
        "aspnet_app_{}_events_audit_success",
        "aspnet.events_audit_success",
        "aspnet",
        "Audit successes in the application.",
        "errors",
        21310,
        ChartType::Line,
        &[dim("events").incremental(|a: &Row| a.raw("Audit Success Events Raised"))],
    ),
    chart(
        "aspnet_app_{}_events_audit_failure",
        "aspnet.events_audit_failure",
        "aspnet",
        "Audit Failure Events Raised",
        "failures",
        21311,
        ChartType::Line,
        &[dim("audit").incremental(|a: &Row| a.raw("Audit Failure Events Raised"))],
    ),
    chart(
        "aspnet_app_{}_membership_auth_success",
        "aspnet.membership_auth_success",
        "aspnet",
        "Membership Authentication Success.",
        "auth",
        21312,
        ChartType::Line,
        &[dim("success").absolute(|a: &Row| a.raw("Membership Authentication Success"))],
    ),
    chart(
        "aspnet_app_{}_membership_auth_failure",
        "aspnet.membership_auth_failure",
        "aspnet",
        "Membership Authentication Failure.",
        "auth",
        21313,
        ChartType::Line,
        &[dim("failure").absolute(|a: &Row| a.raw("Membership Authentication Failure"))],
    ),
    chart(
        "aspnet_app_{}_form_authentication_success",
        "aspnet.form_authentication_success",
        "aspnet",
        "Forms Authentication Success.",
        "auth",
        21314,
        ChartType::Line,
        &[dim("success").absolute(|a: &Row| a.raw("Forms Authentication Success"))],
    ),
    chart(
        "aspnet_app_{}_form_authentication_failure",
        "aspnet.form_authentication_failure",
        "aspnet",
        "Forms Authentication Failure.",
        "auth",
        21315,
        ChartType::Line,
        &[dim("failure").absolute(|a: &Row| a.raw("Forms Authentication Failure"))],
    ),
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
                    let instance = Instance::new(row.name()).sanitized();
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
