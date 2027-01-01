// SPDX-License-Identifier: GPL-3.0-or-later
//! The web sites: an instance of `Web Service` for each. Windows counts all of it for the site already.

use nd_collect_framework::perf::{Object, Row};

use nd_collect_framework::ChartType;

use crate::{ChartDef, Value, dim};

pub(super) static SITES: Object = Object {
    name: "Web Service",
    counters: &[
        "Total Bytes Received",
        "Total Bytes Sent",
        "Total Files Received",
        "Total Files Sent",
        "Current Connections",
        "Total Connection Attempts (all instances)",
        "Current Anonymous Users",
        "Current NonAnonymous Users",
        "Current ISAPI Extension Requests",
        "Total ISAPI Extension Requests",
        "Total Locked Errors",
        "Total Not Found Errors",
        "Total Logon Attempts",
        "Service Uptime",
        "Options Requests/sec",
        "Get Requests/sec",
        "Post Requests/sec",
        "Head Requests/sec",
        "Put Requests/sec",
        "Delete Requests/sec",
        "Trace Requests/sec",
        "Move Requests/sec",
        "Copy Requests/sec",
        "Mkcol Requests/sec",
        "Propfind Requests/sec",
        "Proppatch Requests/sec",
        "Search Requests/sec",
        "Lock Requests/sec",
        "Unlock Requests/sec",
        "Other Request Methods/sec",
        "Current Blocked Async I/O Requests",
        "Current CGI Requests",
        "Total Anonymous Users",
        "Total NonAnonymous Users",
        "Total Blocked Async I/O Requests",
        "Total CGI Requests",
        "Total Rejected Async I/O Requests",
    ],
};

/// One counter for each method of HTTP; their sum is the rate of all requests.
const METHODS: [&str; 16] = [
    "Options Requests/sec",
    "Get Requests/sec",
    "Post Requests/sec",
    "Head Requests/sec",
    "Put Requests/sec",
    "Delete Requests/sec",
    "Trace Requests/sec",
    "Move Requests/sec",
    "Copy Requests/sec",
    "Mkcol Requests/sec",
    "Propfind Requests/sec",
    "Proppatch Requests/sec",
    "Search Requests/sec",
    "Lock Requests/sec",
    "Unlock Requests/sec",
    "Other Request Methods/sec",
];

fn all_requests(site: &Row) -> Value {
    let counts = METHODS
        .iter()
        .map(|method| site.sample(method).map(|s| s.value));
    Value::or_gap(counts.sum::<Option<u64>>())
}

const CHART: ChartDef<Row> = ChartDef {
    type_id: "iis",
    ..ChartDef::LINE
};

pub(super) static SITE_CHARTS: [ChartDef<Row>; 18] = [
    ChartDef {
        id: "website_{}_traffic",
        context: "iis.website_traffic",
        family: "traffic",
        title: "Website traffic",
        units: "bytes/s",
        priority: 21002,
        kind: ChartType::Area,
        dims: &[
            dim("received").incremental(|s: &Row| s.raw("Total Bytes Received")),
            dim("sent")
                .scale(-1, 1)
                .incremental(|s: &Row| s.raw("Total Bytes Sent")),
        ],
        ..CHART
    },
    ChartDef {
        id: "website_{}_ftp_file_transfer_rate",
        context: "iis.website_ftp_file_transfer_rate",
        family: "traffic",
        title: "Website file transfer rate",
        units: "files/s",
        priority: 21003,
        dims: &[
            dim("received").incremental(|s: &Row| s.raw("Total Files Received")),
            dim("sent")
                .scale(-1, 1)
                .incremental(|s: &Row| s.raw("Total Files Sent")),
        ],
        ..CHART
    },
    ChartDef {
        id: "website_{}_active_connections_count",
        context: "iis.website_active_connections_count",
        family: "connections",
        title: "Website active connections",
        units: "connections",
        priority: 21004,
        dims: &[dim("active").absolute(|s: &Row| s.raw("Current Connections"))],
        ..CHART
    },
    ChartDef {
        id: "website_{}_connection_attempts_rate",
        context: "iis.website_connection_attempts_rate",
        family: "connections",
        title: "Website connections attempts",
        units: "attempts/s",
        priority: 21005,
        dims: &[dim("connection")
            .incremental(|s: &Row| s.raw("Total Connection Attempts (all instances)"))],
        ..CHART
    },
    ChartDef {
        id: "website_{}_users_count",
        context: "iis.website_users_count",
        family: "requests",
        title: "Website users with pending requests",
        units: "users",
        priority: 21006,
        kind: ChartType::Stacked,
        dims: &[
            dim("anonymous").absolute(|s: &Row| s.raw("Current Anonymous Users")),
            dim("non_anonymous").absolute(|s: &Row| s.raw("Current NonAnonymous Users")),
        ],
        ..CHART
    },
    ChartDef {
        id: "website_{}_isapi_extension_requests_count",
        context: "iis.website_isapi_extension_requests_count",
        family: "requests",
        title: "ISAPI extension requests",
        units: "requests",
        priority: 21007,
        dims: &[dim("isapi").absolute(|s: &Row| s.raw("Current ISAPI Extension Requests"))],
        ..CHART
    },
    ChartDef {
        id: "website_{}_isapi_extension_requests_rate",
        context: "iis.website_isapi_extension_requests_rate",
        family: "requests",
        title: "Website extensions request",
        units: "requests/s",
        priority: 21008,
        dims: &[dim("isapi").incremental(|s: &Row| s.raw("Total ISAPI Extension Requests"))],
        ..CHART
    },
    ChartDef {
        id: "website_{}_errors_rate",
        context: "iis.website_errors_rate",
        family: "requests",
        title: "Website errors",
        units: "errors/s",
        priority: 21009,
        kind: ChartType::Stacked,
        dims: &[
            dim("document_locked").incremental(|s: &Row| s.raw("Total Locked Errors")),
            dim("document_not_found").incremental(|s: &Row| s.raw("Total Not Found Errors")),
        ],
        ..CHART
    },
    ChartDef {
        id: "website_{}_logon_attempts_rate",
        context: "iis.website_logon_attempts_rate",
        family: "logon",
        title: "Website logon attempts",
        units: "attempts/s",
        priority: 21010,
        dims: &[dim("logon").incremental(|s: &Row| s.raw("Total Logon Attempts"))],
        ..CHART
    },
    ChartDef {
        id: "website_{}_uptime",
        context: "iis.website_uptime",
        family: "uptime",
        title: "Website uptime",
        units: "seconds",
        priority: 21011,
        dims: &[dim("uptime").absolute(|s: &Row| s.raw("Service Uptime"))],
        ..CHART
    },
    ChartDef {
        id: "website_{}_requests_rate",
        context: "iis.website_requests_rate",
        family: "requests",
        title: "Website requests rate",
        units: "requests/s",
        priority: 21000,
        dims: &[dim("requests").incremental(|s: &Row| all_requests(s))],
        ..CHART
    },
    ChartDef {
        id: "website_{}_requests_by_type_rate",
        context: "iis.website_requests_by_type_rate",
        family: "requests",
        title: "Website requests rate",
        units: "requests/s",
        priority: 21001,
        kind: ChartType::Stacked,
        dims: &[
            dim("options").incremental(|s: &Row| s.raw("Options Requests/sec")),
            dim("get").incremental(|s: &Row| s.raw("Get Requests/sec")),
            dim("post").incremental(|s: &Row| s.raw("Post Requests/sec")),
            dim("head").incremental(|s: &Row| s.raw("Head Requests/sec")),
            dim("put").incremental(|s: &Row| s.raw("Put Requests/sec")),
            dim("delete").incremental(|s: &Row| s.raw("Delete Requests/sec")),
            dim("trace").incremental(|s: &Row| s.raw("Trace Requests/sec")),
            dim("move").incremental(|s: &Row| s.raw("Move Requests/sec")),
            dim("copy").incremental(|s: &Row| s.raw("Copy Requests/sec")),
            dim("mkcol").incremental(|s: &Row| s.raw("Mkcol Requests/sec")),
            dim("propfind").incremental(|s: &Row| s.raw("Propfind Requests/sec")),
            dim("proppatch").incremental(|s: &Row| s.raw("Proppatch Requests/sec")),
            dim("search").incremental(|s: &Row| s.raw("Search Requests/sec")),
            dim("lock").incremental(|s: &Row| s.raw("Lock Requests/sec")),
            dim("unlock").incremental(|s: &Row| s.raw("Unlock Requests/sec")),
            dim("other").incremental(|s: &Row| s.raw("Other Request Methods/sec")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_site_{}_blocked_async_io",
        context: "iis.website_blocked_async_io_requests",
        family: "requests",
        title: "Website blocked async I/O requests",
        units: "requests",
        priority: 25000,
        dims: &[dim("blocked").absolute(|s: &Row| s.raw("Current Blocked Async I/O Requests"))],
        ..CHART
    },
    ChartDef {
        id: "iis_site_{}_cgi_requests",
        context: "iis.website_cgi_requests",
        family: "requests",
        title: "Website active CGI requests",
        units: "requests",
        priority: 25001,
        dims: &[dim("active").absolute(|s: &Row| s.raw("Current CGI Requests"))],
        ..CHART
    },
    ChartDef {
        id: "iis_site_{}_users_total",
        context: "iis.website_users_total_rate",
        family: "users",
        title: "Website total user counts",
        units: "users/s",
        priority: 25002,
        dims: &[
            dim("anonymous").incremental(|s: &Row| s.raw("Total Anonymous Users")),
            dim("non_anonymous").incremental(|s: &Row| s.raw("Total NonAnonymous Users")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_site_{}_blocked_async_io_total",
        context: "iis.website_blocked_async_io_requests_rate",
        family: "requests",
        title: "Website total blocked async I/O requests",
        units: "requests/s",
        priority: 25003,
        dims: &[dim("requests").incremental(|s: &Row| s.raw("Total Blocked Async I/O Requests"))],
        ..CHART
    },
    ChartDef {
        id: "iis_site_{}_cgi_requests_total",
        context: "iis.website_cgi_requests_rate",
        family: "requests",
        title: "Website CGI requests",
        units: "requests/s",
        priority: 25004,
        dims: &[dim("requests").incremental(|s: &Row| s.raw("Total CGI Requests"))],
        ..CHART
    },
    ChartDef {
        id: "iis_site_{}_rejected_async_io_total",
        context: "iis.website_rejected_async_io_requests_rate",
        family: "requests",
        title: "Website rejected async I/O requests",
        units: "requests/s",
        priority: 25006,
        dims: &[dim("requests").incremental(|s: &Row| s.raw("Total Rejected Async I/O Requests"))],
        ..CHART
    },
];
