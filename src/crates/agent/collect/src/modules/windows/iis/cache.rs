// SPDX-License-Identifier: GPL-3.0-or-later
//! The caches of the server as a whole: `Web Service Cache`.

use nd_collect_framework::perf::{Object, Row};

use nd_collect_framework::ChartType;

use crate::{ChartDef, dim};

pub(super) static CACHE: Object = Object {
    name: "Web Service Cache",
    counters: &[
        "Active Flushed Entries",
        "Current File Cache Memory Usage",
        "Maximum File Cache Memory Usage",
        "File Cache Flushes",
        "File Cache Hits",
        "File Cache Misses",
        "Current Files Cached",
        "Total Files Cached",
        "Total Flushed Files",
        "URI Cache Flushes",
        "Kernel: URI Cache Flushes",
        "URI Cache Hits",
        "Kernel: URI Cache Hits",
        "URI Cache Misses",
        "Kernel: URI Cache Misses",
        "Current URIs Cached",
        "Kernel: Current URIs Cached",
        "Total URIs Cached",
        "Kernel: Total URIs Cached",
        "Total Flushed URIs",
        "Kernel: Total Flushed URIs",
        "Current Metadata Cached",
        "Metadata Cache Flushes",
        "Metadata Cache Hits",
        "Metadata Cache Misses",
        "Total Metadata Cached",
        "Total Flushed Metadata",
        "Output Cache Current Flushed Items",
        "Output Cache Current Items",
        "Output Cache Current Memory Usage",
        "Output Cache Total Hits",
        "Output Cache Total Misses",
        "Output Cache Total Flushed Items",
        "Output Cache Total Flushes",
    ],
};

const CHART: ChartDef<Row> = ChartDef {
    type_id: "iis",
    ..ChartDef::LINE
};

pub(super) static CACHE_CHARTS: [ChartDef<Row>; 20] = [
    ChartDef {
        id: "iis_server_cache_global_active_flushed_entries",
        context: "iis.server_cache_active_flushed_entries",
        family: "cache",
        title: "IIS server cache entries pending flush",
        units: "entries",
        priority: 25300,
        dims: &[dim("entries").absolute(|c: &Row| c.raw("Active Flushed Entries"))],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_file_cache_memory",
        context: "iis.server_file_cache_memory",
        family: "cache",
        title: "IIS server file cache memory",
        units: "bytes",
        priority: 25301,
        dims: &[
            dim("used").absolute(|c: &Row| c.raw("Current File Cache Memory Usage")),
            dim("maximum").absolute(|c: &Row| c.raw("Maximum File Cache Memory Usage")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_file_cache_flushes",
        context: "iis.server_file_cache_flushes",
        family: "cache",
        title: "IIS server file cache flushes",
        units: "flushes/s",
        priority: 25303,
        dims: &[dim("flushes").incremental(|c: &Row| c.raw("File Cache Flushes"))],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_file_cache_queries",
        context: "iis.server_file_cache_queries",
        family: "cache",
        title: "IIS server file cache hits and misses",
        units: "queries/s",
        priority: 25304,
        dims: &[
            dim("hits").incremental(|c: &Row| c.raw("File Cache Hits")),
            dim("misses").incremental(|c: &Row| c.raw("File Cache Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_files_cached",
        context: "iis.server_files_cached",
        family: "cache",
        title: "Files in the IIS server cache",
        units: "files",
        priority: 25306,
        dims: &[dim("files").absolute(|c: &Row| c.raw("Current Files Cached"))],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_files_cache_rate",
        context: "iis.server_files_cache_rate",
        family: "cache",
        title: "IIS server files added to and removed from cache",
        units: "files/s",
        priority: 25307,
        dims: &[
            dim("cached").incremental(|c: &Row| c.raw("Total Files Cached")),
            dim("flushed").incremental(|c: &Row| c.raw("Total Flushed Files")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_uri_flushes",
        context: "iis.server_uri_cache_flushes",
        family: "cache",
        title: "IIS URI cache flushes",
        units: "flushes/s",
        priority: 25309,
        dims: &[
            dim("user").incremental(|c: &Row| c.raw("URI Cache Flushes")),
            dim("kernel").incremental(|c: &Row| c.raw("Kernel: URI Cache Flushes")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_uri_queries",
        context: "iis.server_uri_cache_queries",
        family: "cache",
        title: "IIS URI cache hits and misses",
        units: "queries/s",
        priority: 25311,
        dims: &[
            dim("user_hits").incremental(|c: &Row| c.raw("URI Cache Hits")),
            dim("kernel_hits").incremental(|c: &Row| c.raw("Kernel: URI Cache Hits")),
            dim("user_misses").incremental(|c: &Row| c.raw("URI Cache Misses")),
            dim("kernel_misses").incremental(|c: &Row| c.raw("Kernel: URI Cache Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_uris_cached",
        context: "iis.server_uris_cached",
        family: "cache",
        title: "URIs in the IIS cache",
        units: "uris",
        priority: 25315,
        dims: &[
            dim("user").absolute(|c: &Row| c.raw("Current URIs Cached")),
            dim("kernel").absolute(|c: &Row| c.raw("Kernel: Current URIs Cached")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_uris_cached_total",
        context: "iis.server_uris_cached_rate",
        family: "cache",
        title: "IIS URI cache additions",
        units: "uris/s",
        priority: 25317,
        dims: &[
            dim("user").incremental(|c: &Row| c.raw("Total URIs Cached")),
            dim("kernel").incremental(|c: &Row| c.raw("Kernel: Total URIs Cached")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_uris_flushed",
        context: "iis.server_uris_flushed_rate",
        family: "cache",
        title: "IIS URI cache removals",
        units: "uris/s",
        priority: 25319,
        dims: &[
            dim("user").incremental(|c: &Row| c.raw("Total Flushed URIs")),
            dim("kernel").incremental(|c: &Row| c.raw("Kernel: Total Flushed URIs")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_metadata_cached",
        context: "iis.server_metadata_cached",
        family: "cache",
        title: "Metadata blocks in the IIS cache",
        units: "blocks",
        priority: 25321,
        dims: &[dim("blocks").absolute(|c: &Row| c.raw("Current Metadata Cached"))],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_metadata_flushes",
        context: "iis.server_metadata_flushes",
        family: "cache",
        title: "IIS metadata cache flushes",
        units: "flushes/s",
        priority: 25322,
        dims: &[dim("flushes").incremental(|c: &Row| c.raw("Metadata Cache Flushes"))],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_metadata_queries",
        context: "iis.server_metadata_queries",
        family: "cache",
        title: "IIS metadata cache hits and misses",
        units: "queries/s",
        priority: 25323,
        dims: &[
            dim("hits").incremental(|c: &Row| c.raw("Metadata Cache Hits")),
            dim("misses").incremental(|c: &Row| c.raw("Metadata Cache Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_metadata_cache_rate",
        context: "iis.server_metadata_cache_rate",
        family: "cache",
        title: "IIS metadata blocks added to and removed from cache",
        units: "blocks/s",
        priority: 25325,
        dims: &[
            dim("cached").incremental(|c: &Row| c.raw("Total Metadata Cached")),
            dim("flushed").incremental(|c: &Row| c.raw("Total Flushed Metadata")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_output_items",
        context: "iis.server_output_cache_items",
        family: "cache",
        title: "IIS output cache items",
        units: "items",
        priority: 25327,
        dims: &[
            dim("flushed").absolute(|c: &Row| c.raw("Output Cache Current Flushed Items")),
            dim("current").absolute(|c: &Row| c.raw("Output Cache Current Items")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_output_memory",
        context: "iis.server_output_cache_memory",
        family: "cache",
        title: "IIS output cache memory",
        units: "bytes",
        priority: 25329,
        kind: ChartType::Area,
        dims: &[dim("used").absolute(|c: &Row| c.raw("Output Cache Current Memory Usage"))],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_output_queries",
        context: "iis.server_output_cache_queries",
        family: "cache",
        title: "IIS output cache hits and misses",
        units: "queries/s",
        priority: 25330,
        dims: &[
            dim("hits").incremental(|c: &Row| c.raw("Output Cache Total Hits")),
            dim("misses").incremental(|c: &Row| c.raw("Output Cache Total Misses")),
        ],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_output_flushed",
        context: "iis.server_output_cache_flushed",
        family: "cache",
        title: "IIS output cache items flushed",
        units: "items/s",
        priority: 25332,
        dims: &[dim("items").incremental(|c: &Row| c.raw("Output Cache Total Flushed Items"))],
        ..CHART
    },
    ChartDef {
        id: "iis_server_cache_global_output_flushes",
        context: "iis.server_output_cache_flushes",
        family: "cache",
        title: "IIS output cache flushes",
        units: "flushes/s",
        priority: 25333,
        dims: &[dim("flushes").incremental(|c: &Row| c.raw("Output Cache Total Flushes"))],
        ..CHART
    },
];
