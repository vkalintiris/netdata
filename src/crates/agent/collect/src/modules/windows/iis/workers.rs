// SPDX-License-Identifier: GPL-3.0-or-later
//! The worker processes: an instance of `W3SVC_W3WP` for each, named `<process id>_<pool>`. The user sees one set of
//! charts for each pool: the numbers of its processes added up, or the largest of a limit that each process has.

use nd_collect_framework::perf::{Object, Row};

use nd_collect_framework::ChartType;

use crate::{ChartDef, dim, modules::windows::summed::Sum};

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

const CHART: ChartDef<Sum> = ChartDef {
    type_id: "iis",
    ..ChartDef::LINE
};

pub(super) static WORKER_CHARTS: [ChartDef<Sum>; 32] = [
    ChartDef {
        id: "w3svc_w3wp_{}_active_threads",
        context: "iis.w3svc_w3wp_active_threads",
        family: "w3svc w3wp",
        title: "Threads actively processing requests in the worker process",
        units: "threads",
        priority: 21023,
        dims: &[dim("active").absolute(|w: &Sum| w.sum("Active Threads Count"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_requests_total",
        context: "iis.w3svc_w3wp_requests_total",
        family: "w3svc w3wp",
        title: "HTTP requests served by the worker process.",
        units: "requests/s",
        priority: 21024,
        dims: &[dim("requests").incremental(|w: &Sum| w.grown("Total HTTP Requests Served"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_requests_active",
        context: "iis.w3svc_w3wp_requests_active",
        family: "w3svc w3wp",
        title: "Current number of requests being processed by the worker process",
        units: "requests",
        priority: 21025,
        dims: &[dim("active").absolute(|w: &Sum| w.sum("Active Requests"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_file_cache_mem_usage",
        context: "iis.w3svc_w3wp_file_cache_mem_usage",
        family: "w3svc w3wp",
        title: "Current memory usage by the worker process.",
        units: "bytes",
        priority: 21026,
        kind: ChartType::Area,
        dims: &[dim("used").absolute(|w: &Sum| w.sum("Current File Cache Memory Usage"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_files_cache_total",
        context: "iis.w3svc_w3wp_files_cache_total",
        family: "w3svc w3wp",
        title: "Files whose contents were ever added to the cache",
        units: "files/s",
        priority: 21027,
        dims: &[dim("cached_files").incremental(|w: &Sum| w.grown("Total Files Cached"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_files_flushed_total",
        context: "iis.w3svc_w3wp_files_flushed_total",
        family: "w3svc w3wp",
        title: "File handles that have been removed from the cache",
        units: "flushes/s",
        priority: 21028,
        dims: &[dim("file_handles").incremental(|w: &Sum| w.grown("Total Flushed Files"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_uri_cache_flushed",
        context: "iis.w3svc_w3wp_uri_cache_flushed",
        family: "w3svc w3wp",
        title: "URI cache flushes",
        units: "flushes/s",
        priority: 21029,
        dims: &[dim("cached_uris").incremental(|w: &Sum| w.grown("Total Flushed URIs"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_total_uri_cached",
        context: "iis.w3svc_w3wp_total_uri_cached",
        family: "w3svc w3wp",
        title: "URI information blocks added to the cache",
        units: "blocks/s",
        priority: 21030,
        dims: &[dim("uri_cache_blocks").incremental(|w: &Sum| w.grown("Total URIs Cached"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_total_metadata_cache",
        context: "iis.w3svc_w3wp_total_metadata_cached",
        family: "w3svc w3wp",
        title: "Metadata information blocks added to the user-mode cache",
        units: "blocks/s",
        priority: 21031,
        dims: &[dim("metadata_blocks").incremental(|w: &Sum| w.grown("Total Metadata Cached"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_total_metadata_flushed",
        context: "iis.w3svc_w3wp_total_metadata_flushed",
        family: "w3svc w3wp",
        title: "User-mode metadata cache flushed",
        units: "flushes/s",
        priority: 21032,
        dims: &[dim("metadata_blocks").incremental(|w: &Sum| w.grown("Total Flushed Metadata"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_output_cache_active_flushed_items",
        context: "iis.w3svc_w3wp_output_cache_active_flushed_items",
        family: "w3svc w3wp",
        title: "Items flushed but still in memory for active responses",
        units: "items",
        priority: 21033,
        dims: &[dim("used").absolute(|w: &Sum| w.sum("Output Cache Current Flushed Items"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_output_cache_memory_usage",
        context: "iis.w3svc_w3wp_output_cache_memory_usage",
        family: "w3svc w3wp",
        title: "Current number of bytes used by output cache",
        units: "bytes",
        priority: 21034,
        kind: ChartType::Area,
        dims: &[dim("used").absolute(|w: &Sum| w.sum("Output Cache Current Memory Usage"))],
        ..CHART
    },
    ChartDef {
        id: "w3svc_w3wp_{}_output_cache_flushed_total",
        context: "iis.w3svc_w3wp_output_cache_flushed_total",
        family: "w3svc w3wp",
        title: "Flushes of output cache",
        units: "flushes/s",
        priority: 21035,
        dims: &[dim("output_cache_entries")
            .incremental(|w: &Sum| w.grown("Output Cache Total Flushes"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_maximum_threads",
        context: "iis.w3svc_w3wp_maximum_threads",
        family: "w3svc w3wp",
        title: "Maximum worker threads",
        units: "threads",
        priority: 25100,
        dims: &[dim("threads").absolute(|w: &Sum| w.largest("Maximum Threads Count"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_active_flushed_entries",
        context: "iis.w3svc_w3wp_active_flushed_entries",
        family: "w3svc w3wp",
        title: "Worker cache entries pending flush",
        units: "entries",
        priority: 25101,
        dims: &[dim("entries").absolute(|w: &Sum| w.sum("Active Flushed Entries"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_file_cache_max_memory",
        context: "iis.w3svc_w3wp_file_cache_max_memory",
        family: "w3svc w3wp",
        title: "Maximum worker file cache memory",
        units: "bytes",
        priority: 25102,
        dims: &[dim("used").absolute(|w: &Sum| w.largest("Maximum File Cache Memory Usage"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_file_cache_flushes",
        context: "iis.w3svc_w3wp_file_cache_flushes",
        family: "w3svc w3wp",
        title: "Worker file cache flushes",
        units: "flushes/s",
        priority: 25103,
        dims: &[dim("flushes").incremental(|w: &Sum| w.grown("File Cache Flushes"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_file_cache_queries",
        context: "iis.w3svc_w3wp_file_cache_queries",
        family: "w3svc w3wp",
        title: "Worker file cache hits and misses",
        units: "queries/s",
        priority: 25104,
        dims: &[
            dim("hits").incremental(|w: &Sum| w.grown("File Cache Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("File Cache Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_files_cached",
        context: "iis.w3svc_w3wp_files_cached",
        family: "w3svc w3wp",
        title: "Files currently in the worker file cache",
        units: "files",
        priority: 25106,
        dims: &[dim("files").absolute(|w: &Sum| w.sum("Current Files Cached"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_uri_cache_queries",
        context: "iis.w3svc_w3wp_uri_cache_queries",
        family: "w3svc w3wp",
        title: "Worker URI cache hits and misses",
        units: "queries/s",
        priority: 25107,
        dims: &[
            dim("hits").incremental(|w: &Sum| w.grown("URI Cache Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("URI Cache Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_uris_cached",
        context: "iis.w3svc_w3wp_uris_cached",
        family: "w3svc w3wp",
        title: "URIs currently in the worker cache",
        units: "uris",
        priority: 25109,
        dims: &[dim("uris").absolute(|w: &Sum| w.sum("Current URIs Cached"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_metadata_cache_queries",
        context: "iis.w3svc_w3wp_metadata_cache_queries",
        family: "w3svc w3wp",
        title: "Worker metadata cache hits and misses",
        units: "queries/s",
        priority: 25110,
        dims: &[
            dim("hits").incremental(|w: &Sum| w.grown("Metadata Cache Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("Metadata Cache Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_metadata_cached",
        context: "iis.w3svc_w3wp_metadata_cached",
        family: "w3svc w3wp",
        title: "Metadata currently in the worker cache",
        units: "blocks",
        priority: 25112,
        dims: &[dim("blocks").absolute(|w: &Sum| w.sum("Current Metadata Cached"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_metadata_cache_flushes",
        context: "iis.w3svc_w3wp_metadata_cache_flushes",
        family: "w3svc w3wp",
        title: "Worker metadata cache flushes",
        units: "flushes/s",
        priority: 25113,
        dims: &[dim("flushes").incremental(|w: &Sum| w.grown("Metadata Cache Flushes"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_output_cache_items",
        context: "iis.w3svc_w3wp_output_cache_items",
        family: "w3svc w3wp",
        title: "Items currently in the worker output cache",
        units: "items",
        priority: 25114,
        dims: &[dim("items").absolute(|w: &Sum| w.sum("Output Cache Current Items"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_output_cache_queries",
        context: "iis.w3svc_w3wp_output_cache_queries",
        family: "w3svc w3wp",
        title: "Worker output cache hits and misses",
        units: "queries/s",
        priority: 25115,
        dims: &[
            dim("hits").incremental(|w: &Sum| w.grown("Output Cache Total Hits")),
            dim("misses").incremental(|w: &Sum| w.grown("Output Cache Total Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_output_cache_flushed_items",
        context: "iis.w3svc_w3wp_output_cache_flushed_items",
        family: "w3svc w3wp",
        title: "Worker output cache items flushed",
        units: "items/s",
        priority: 25117,
        dims: &[dim("items").incremental(|w: &Sum| w.grown("Output Cache Total Flushed Items"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_http_responses",
        context: "iis.w3svc_w3wp_http_responses",
        family: "w3svc w3wp",
        title: "Worker HTTP responses by status",
        units: "percentage",
        priority: 25118,
        dims: &[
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
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_websocket_active",
        context: "iis.w3svc_w3wp_websocket_active_requests",
        family: "w3svc w3wp",
        title: "Active worker WebSocket requests",
        units: "requests",
        priority: 25122,
        dims: &[dim("active").absolute(|w: &Sum| w.sum("WebSocket Active Requests"))],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_websocket_attempts",
        context: "iis.w3svc_w3wp_websocket_connection_attempts",
        family: "w3svc w3wp",
        title: "Worker WebSocket connection attempts",
        units: "connections/s",
        priority: 25123,
        dims: &[
            dim("attempts").incremental(|w: &Sum| w.grown("WebSocket Connection Attempts / Sec"))
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_websocket_accepted",
        context: "iis.w3svc_w3wp_websocket_connections_accepted",
        family: "w3svc w3wp",
        title: "Worker WebSocket connections accepted",
        units: "connections/s",
        priority: 25124,
        dims: &[
            dim("accepted").incremental(|w: &Sum| w.grown("WebSocket Connections Accepted / Sec"))
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_worker_{}_websocket_rejected",
        context: "iis.w3svc_w3wp_websocket_connections_rejected",
        family: "w3svc w3wp",
        title: "Worker WebSocket connections rejected",
        units: "connections/s",
        priority: 25125,
        dims: &[
            dim("rejected").incremental(|w: &Sum| w.grown("WebSocket Connections Rejected / Sec"))
        ],
        ..CHART
    },
];
