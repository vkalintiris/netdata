// SPDX-License-Identifier: GPL-3.0-or-later
//! The worker processes: an instance of `W3SVC_W3WP` for each, named `<process id>_<pool>`. The user sees one set of
//! charts for each pool: the numbers of its processes added up, or the largest of a limit that each process has.

use nd_collect_framework::perf::{Object, Row};

use nd_collect_framework::ChartType;

use crate::{ChartDef, Dim, dim, modules::windows::summed::Sum};

pub(super) static WORKERS: Object = Object {
    name: "W3SVC_W3WP",
    counters: &[
        "Active Threads Count",
        "Total HTTP Requests Served",
        "Active Requests",
        "Current File Cache Memory Usage",
        "Total Files Cached",
        "Total Flushed Files",
        "Total Flushed URIs",
        "Total URIs Cached",
        "Total Metadata Cached",
        "Total Flushed Metadata",
        "Output Cache Current Flushed Items",
        "Output Cache Current Memory Usage",
        "Output Cache Total Flushes",
        "Maximum Threads Count",
        "Active Flushed Entries",
        "Maximum File Cache Memory Usage",
        "File Cache Flushes",
        "File Cache Hits",
        "File Cache Misses",
        "Current Files Cached",
        "URI Cache Hits",
        "URI Cache Misses",
        "Current URIs Cached",
        "Metadata Cache Hits",
        "Metadata Cache Misses",
        "Current Metadata Cached",
        "Metadata Cache Flushes",
        "Output Cache Current Items",
        "Output Cache Total Hits",
        "Output Cache Total Misses",
        "Output Cache Total Flushed Items",
        "% 401 HTTP Response Sent",
        "% 403 HTTP Response Sent",
        "% 404 HTTP Response Sent",
        "% 500 HTTP Response Sent",
        "WebSocket Active Requests",
        "WebSocket Connection Attempts / Sec",
        "WebSocket Connections Accepted / Sec",
        "WebSocket Connections Rejected / Sec",
    ],
};

/// The pool of a worker. Windows may number the names of the workers of one pool, as in `1234_pool#1`; a pool may have
/// such a name itself, so the number is cut only where what is left is known.
pub(super) fn pool_of<'a>(
    instance: &'a str,
    is_pool: impl Fn(&str) -> bool,
    instances: &[Row],
) -> Option<&'a str> {
    let (pid, name) = instance.split_once('_')?;
    if pid.is_empty() || name.is_empty() {
        return None;
    }
    if is_pool(name) {
        return Some(name);
    }
    let numbered = name.rsplit_once('#').filter(|(base, number)| {
        !base.is_empty() && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
    });
    let is_known = |base: &str| {
        let twin = format!("{pid}_{base}");
        is_pool(base) || instances.iter().any(|row| row.name() == twin)
    };
    match numbered {
        Some((base, _)) if is_known(base) => Some(base),
        _ => Some(name),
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
    dims: &'static [Dim<Sum>],
) -> ChartDef<Sum> {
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

pub(super) static WORKER_CHARTS: [ChartDef<Sum>; 32] = [
    chart(
        "w3svc_w3wp_{}_active_threads",
        "iis.w3svc_w3wp_active_threads",
        "w3svc w3wp",
        "Threads actively processing requests in the worker process",
        "threads",
        21023,
        ChartType::Line,
        &[dim("active").absolute(|w: &Sum| w.sum("Active Threads Count"))],
    ),
    chart(
        "w3svc_w3wp_{}_requests_total",
        "iis.w3svc_w3wp_requests_total",
        "w3svc w3wp",
        "HTTP requests served by the worker process.",
        "requests/s",
        21024,
        ChartType::Line,
        &[dim("requests").incremental(|w: &Sum| w.grown("Total HTTP Requests Served"))],
    ),
    chart(
        "w3svc_w3wp_{}_requests_active",
        "iis.w3svc_w3wp_requests_active",
        "w3svc w3wp",
        "Current number of requests being processed by the worker process",
        "requests",
        21025,
        ChartType::Line,
        &[dim("active").absolute(|w: &Sum| w.sum("Active Requests"))],
    ),
    chart(
        "w3svc_w3wp_{}_file_cache_mem_usage",
        "iis.w3svc_w3wp_file_cache_mem_usage",
        "w3svc w3wp",
        "Current memory usage by the worker process.",
        "bytes",
        21026,
        ChartType::Area,
        &[dim("used").absolute(|w: &Sum| w.sum("Current File Cache Memory Usage"))],
    ),
    chart(
        "w3svc_w3wp_{}_files_cache_total",
        "iis.w3svc_w3wp_files_cache_total",
        "w3svc w3wp",
        "Files whose contents were ever added to the cache",
        "files/s",
        21027,
        ChartType::Line,
        &[dim("cached_files").incremental(|w: &Sum| w.grown("Total Files Cached"))],
    ),
    chart(
        "w3svc_w3wp_{}_files_flushed_total",
        "iis.w3svc_w3wp_files_flushed_total",
        "w3svc w3wp",
        "File handles that have been removed from the cache",
        "flushes/s",
        21028,
        ChartType::Line,
        &[dim("file_handles").incremental(|w: &Sum| w.grown("Total Flushed Files"))],
    ),
    chart(
        "w3svc_w3wp_{}_uri_cache_flushed",
        "iis.w3svc_w3wp_uri_cache_flushed",
        "w3svc w3wp",
        "URI cache flushes",
        "flushes/s",
        21029,
        ChartType::Line,
        &[dim("cached_uris").incremental(|w: &Sum| w.grown("Total Flushed URIs"))],
    ),
    chart(
        "w3svc_w3wp_{}_total_uri_cached",
        "iis.w3svc_w3wp_total_uri_cached",
        "w3svc w3wp",
        "URI information blocks added to the cache",
        "blocks/s",
        21030,
        ChartType::Line,
        &[dim("uri_cache_blocks").incremental(|w: &Sum| w.grown("Total URIs Cached"))],
    ),
    chart(
        "w3svc_w3wp_{}_total_metadata_cache",
        "iis.w3svc_w3wp_total_metadata_cached",
        "w3svc w3wp",
        "Metadata information blocks added to the user-mode cache",
        "blocks/s",
        21031,
        ChartType::Line,
        &[dim("metadata_blocks").incremental(|w: &Sum| w.grown("Total Metadata Cached"))],
    ),
    chart(
        "w3svc_w3wp_{}_total_metadata_flushed",
        "iis.w3svc_w3wp_total_metadata_flushed",
        "w3svc w3wp",
        "User-mode metadata cache flushed",
        "flushes/s",
        21032,
        ChartType::Line,
        &[dim("metadata_blocks").incremental(|w: &Sum| w.grown("Total Flushed Metadata"))],
    ),
    chart(
        "w3svc_w3wp_{}_output_cache_active_flushed_items",
        "iis.w3svc_w3wp_output_cache_active_flushed_items",
        "w3svc w3wp",
        "Items flushed but still in memory for active responses",
        "items",
        21033,
        ChartType::Line,
        &[dim("used").absolute(|w: &Sum| w.sum("Output Cache Current Flushed Items"))],
    ),
    chart(
        "w3svc_w3wp_{}_output_cache_memory_usage",
        "iis.w3svc_w3wp_output_cache_memory_usage",
        "w3svc w3wp",
        "Current number of bytes used by output cache",
        "bytes",
        21034,
        ChartType::Area,
        &[dim("used").absolute(|w: &Sum| w.sum("Output Cache Current Memory Usage"))],
    ),
    chart(
        "w3svc_w3wp_{}_output_cache_flushed_total",
        "iis.w3svc_w3wp_output_cache_flushed_total",
        "w3svc w3wp",
        "Flushes of output cache",
        "flushes/s",
        21035,
        ChartType::Line,
        &[
            dim("output_cache_entries")
                .incremental(|w: &Sum| w.grown("Output Cache Total Flushes")),
        ],
    ),
    chart(
        "iis_worker_{}_maximum_threads",
        "iis.w3svc_w3wp_maximum_threads",
        "w3svc w3wp",
        "Maximum worker threads",
        "threads",
        25100,
        ChartType::Line,
        &[dim("threads").absolute(|w: &Sum| w.largest("Maximum Threads Count"))],
    ),
    chart(
        "iis_worker_{}_active_flushed_entries",
        "iis.w3svc_w3wp_active_flushed_entries",
        "w3svc w3wp",
        "Worker cache entries pending flush",
        "entries",
        25101,
        ChartType::Line,
        &[dim("entries").absolute(|w: &Sum| w.sum("Active Flushed Entries"))],
    ),
    chart(
        "iis_worker_{}_file_cache_max_memory",
        "iis.w3svc_w3wp_file_cache_max_memory",
        "w3svc w3wp",
        "Maximum worker file cache memory",
        "bytes",
        25102,
        ChartType::Line,
        &[dim("used").absolute(|w: &Sum| w.largest("Maximum File Cache Memory Usage"))],
    ),
    chart(
        "iis_worker_{}_file_cache_flushes",
        "iis.w3svc_w3wp_file_cache_flushes",
        "w3svc w3wp",
        "Worker file cache flushes",
        "flushes/s",
        25103,
        ChartType::Line,
        &[dim("flushes").incremental(|w: &Sum| w.grown("File Cache Flushes"))],
    ),
    chart(
        "iis_worker_{}_file_cache_queries",
        "iis.w3svc_w3wp_file_cache_queries",
        "w3svc w3wp",
        "Worker file cache hits and misses",
        "queries/s",
        25104,
        ChartType::Line,
        &[
            dim("hits").incremental(|w: &Sum| w.grown("File Cache Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("File Cache Misses")),
        ],
    ),
    chart(
        "iis_worker_{}_files_cached",
        "iis.w3svc_w3wp_files_cached",
        "w3svc w3wp",
        "Files currently in the worker file cache",
        "files",
        25106,
        ChartType::Line,
        &[dim("files").absolute(|w: &Sum| w.sum("Current Files Cached"))],
    ),
    chart(
        "iis_worker_{}_uri_cache_queries",
        "iis.w3svc_w3wp_uri_cache_queries",
        "w3svc w3wp",
        "Worker URI cache hits and misses",
        "queries/s",
        25107,
        ChartType::Line,
        &[
            dim("hits").incremental(|w: &Sum| w.grown("URI Cache Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("URI Cache Misses")),
        ],
    ),
    chart(
        "iis_worker_{}_uris_cached",
        "iis.w3svc_w3wp_uris_cached",
        "w3svc w3wp",
        "URIs currently in the worker cache",
        "uris",
        25109,
        ChartType::Line,
        &[dim("uris").absolute(|w: &Sum| w.sum("Current URIs Cached"))],
    ),
    chart(
        "iis_worker_{}_metadata_cache_queries",
        "iis.w3svc_w3wp_metadata_cache_queries",
        "w3svc w3wp",
        "Worker metadata cache hits and misses",
        "queries/s",
        25110,
        ChartType::Line,
        &[
            dim("hits").incremental(|w: &Sum| w.grown("Metadata Cache Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("Metadata Cache Misses")),
        ],
    ),
    chart(
        "iis_worker_{}_metadata_cached",
        "iis.w3svc_w3wp_metadata_cached",
        "w3svc w3wp",
        "Metadata currently in the worker cache",
        "blocks",
        25112,
        ChartType::Line,
        &[dim("blocks").absolute(|w: &Sum| w.sum("Current Metadata Cached"))],
    ),
    chart(
        "iis_worker_{}_metadata_cache_flushes",
        "iis.w3svc_w3wp_metadata_cache_flushes",
        "w3svc w3wp",
        "Worker metadata cache flushes",
        "flushes/s",
        25113,
        ChartType::Line,
        &[dim("flushes").incremental(|w: &Sum| w.grown("Metadata Cache Flushes"))],
    ),
    chart(
        "iis_worker_{}_output_cache_items",
        "iis.w3svc_w3wp_output_cache_items",
        "w3svc w3wp",
        "Items currently in the worker output cache",
        "items",
        25114,
        ChartType::Line,
        &[dim("items").absolute(|w: &Sum| w.sum("Output Cache Current Items"))],
    ),
    chart(
        "iis_worker_{}_output_cache_queries",
        "iis.w3svc_w3wp_output_cache_queries",
        "w3svc w3wp",
        "Worker output cache hits and misses",
        "queries/s",
        25115,
        ChartType::Line,
        &[
            dim("hits").incremental(|w: &Sum| w.grown("Output Cache Total Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("Output Cache Total Misses")),
        ],
    ),
    chart(
        "iis_worker_{}_output_cache_flushed_items",
        "iis.w3svc_w3wp_output_cache_flushed_items",
        "w3svc w3wp",
        "Worker output cache items flushed",
        "items/s",
        25117,
        ChartType::Line,
        &[dim("items").incremental(|w: &Sum| w.grown("Output Cache Total Flushed Items"))],
    ),
    chart(
        "iis_worker_{}_http_responses",
        "iis.w3svc_w3wp_http_responses",
        "w3svc w3wp",
        "Worker HTTP responses by status",
        "percentage",
        25118,
        ChartType::Line,
        &[
            dim("401")
                .scale(1, 10000)
                .absolute(|w: &Sum| w.fraction_of_growth("% 401 HTTP Response Sent", 10_000.0)),
            dim("403")
                .scale(1, 10000)
                .absolute(|w: &Sum| w.fraction_of_growth("% 403 HTTP Response Sent", 10_000.0)),
            dim("404")
                .scale(1, 10000)
                .absolute(|w: &Sum| w.fraction_of_growth("% 404 HTTP Response Sent", 10_000.0)),
            dim("500")
                .scale(1, 10000)
                .absolute(|w: &Sum| w.fraction_of_growth("% 500 HTTP Response Sent", 10_000.0)),
        ],
    ),
    chart(
        "iis_worker_{}_websocket_active",
        "iis.w3svc_w3wp_websocket_active_requests",
        "w3svc w3wp",
        "Active worker WebSocket requests",
        "requests",
        25122,
        ChartType::Line,
        &[dim("active").absolute(|w: &Sum| w.sum("WebSocket Active Requests"))],
    ),
    chart(
        "iis_worker_{}_websocket_attempts",
        "iis.w3svc_w3wp_websocket_connection_attempts",
        "w3svc w3wp",
        "Worker WebSocket connection attempts",
        "connections/s",
        25123,
        ChartType::Line,
        &[dim("attempts").incremental(|w: &Sum| w.grown("WebSocket Connection Attempts / Sec"))],
    ),
    chart(
        "iis_worker_{}_websocket_accepted",
        "iis.w3svc_w3wp_websocket_connections_accepted",
        "w3svc w3wp",
        "Worker WebSocket connections accepted",
        "connections/s",
        25124,
        ChartType::Line,
        &[dim("accepted").incremental(|w: &Sum| w.grown("WebSocket Connections Accepted / Sec"))],
    ),
    chart(
        "iis_worker_{}_websocket_rejected",
        "iis.w3svc_w3wp_websocket_connections_rejected",
        "w3svc w3wp",
        "Worker WebSocket connections rejected",
        "connections/s",
        25125,
        ChartType::Line,
        &[dim("rejected").incremental(|w: &Sum| w.grown("WebSocket Connections Rejected / Sec"))],
    ),
];
