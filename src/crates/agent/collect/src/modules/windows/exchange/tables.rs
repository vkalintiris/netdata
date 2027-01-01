// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of Exchange. In a dimension stands the counter that makes it.
//!
//! What exists once for the server is in the tables of [`counter_charts`]. What exists for each process, proxy, workload
//! or queue is a [`Metric`] each, as the name of its chart stands in the middle of the id.

use nd_collect_framework::perf::{CounterType, Object, Row};

use crate::modules::windows::tables::counter_charts;
use crate::{ChartDef, Value, dim};

/// A chart of one instance, and its name in the id of the chart.
pub(super) struct Metric {
    pub(super) name: &'static str,
    pub(super) chart: ChartDef<Row>,
}

/// An object that exists once on a server.
pub(super) struct Service {
    pub(super) object: Object,
    pub(super) charts: &'static [ChartDef<Row>],
}

pub(super) static SERVICES: [Service; 6] = [
    Service {
        object: Object {
            name: "MSExchange OWA",
            counters: OWA_COUNTERS,
        },
        charts: OWA,
    },
    Service {
        object: Object {
            name: "MSExchange ActiveSync",
            counters: ACTIVE_SYNC_COUNTERS,
        },
        charts: ACTIVE_SYNC,
    },
    Service {
        object: Object {
            name: "MSExchangeAutodiscover",
            counters: AUTODISCOVER_COUNTERS,
        },
        charts: AUTODISCOVER,
    },
    Service {
        object: Object {
            name: "MSExchange Availability Service",
            counters: AVAILABILITY_COUNTERS,
        },
        charts: AVAILABILITY,
    },
    Service {
        object: Object {
            name: "MSExchange MapiHttp Emsmdb",
            counters: MAPI_HTTP_COUNTERS,
        },
        charts: MAPI_HTTP,
    },
    Service {
        object: Object {
            name: "MSExchange RpcClientAccess",
            counters: RPC_COUNTERS,
        },
        charts: RPC,
    },
];

macro_rules! metric {
    (
        $name:literal, $context:literal, $family:literal, $priority:literal, $units:literal, $title:literal,
        [$($dim:expr),+ $(,)?]
    ) => {
        Metric {
            name: $name,
            chart: ChartDef {
                type_id: "exchange",
                id: "{}",
                context: concat!("exchange.", $context),
                family: $family,
                priority: $priority,
                units: $units,
                title: $title,
                dims: &[$($dim),+],
                ..ChartDef::LINE
            },
        }
    };
}

/// A getter that reads one counter.
macro_rules! get {
    ($how:ident, $counter:literal) => {
        |row: &Row| $how(row, $counter)
    };
}

macro_rules! raw {
    ($counter:literal) => {
        |row: &Row| row.raw($counter)
    };
}

// The counters of the LDAP requests differ in their types between versions of Exchange, so their charts go by the type
// that a counter has. A type that is not expected makes no chart.

/// The average time of a request, in microseconds.
fn ldap_time(row: &Row, counter: &str) -> Value {
    let Some(sample) = row.sample(counter) else {
        return Value::Absent;
    };
    // the value of a timer is in seconds, and that of a sum of milliseconds in milliseconds
    let microseconds = match sample.kind {
        CounterType::AVERAGE_TIMER => 1e6,
        CounterType::AVERAGE_BULK => 1e3,
        CounterType::RAWCOUNT | CounterType::LARGE_RAWCOUNT => {
            return Value::or_gap(sample.value.checked_mul(1000));
        }
        _ => return Value::Absent,
    };
    let value = row.value(counter);
    value.map_or(Value::Gap, |value| Value::scaled(value, microseconds))
}

/// How many requests there were: the base of the average, which counts them.
fn ldap_operations(row: &Row, counter: &str) -> Value {
    let sample = row.sample(counter);
    let average = [CounterType::AVERAGE_TIMER, CounterType::AVERAGE_BULK];
    match sample.filter(|sample| average.contains(&sample.kind)) {
        Some(sample) => Value::or_gap(sample.base),
        None => Value::Absent,
    }
}

/// A count that only grows.
fn running_count(row: &Row, counter: &str) -> Value {
    let types = [
        CounterType::COUNTER,
        CounterType::BULK_COUNT,
        CounterType::SAMPLE_COUNTER,
    ];
    of_types(row, counter, &types)
}

/// A rate that Exchange has calculated itself.
fn own_rate(row: &Row, counter: &str) -> Value {
    let types = [CounterType::RAWCOUNT, CounterType::LARGE_RAWCOUNT];
    of_types(row, counter, &types)
}

fn of_types(row: &Row, counter: &str, types: &[CounterType]) -> Value {
    let sample = row.sample(counter);
    let sample = sample.filter(|sample| types.contains(&sample.kind));
    Value::or_absent(sample.map(|sample| sample.value))
}

fn is_set(row: &Row, counter: &str) -> Value {
    Value::or_gap(row.sample(counter).map(|sample| sample.value != 0))
}

fn is_clear(row: &Row, counter: &str) -> Value {
    Value::or_gap(row.sample(counter).map(|sample| sample.value == 0))
}

counter_charts! {
    type_id: "exchange", contexts: "exchange.", rates: Row::raw, gauges: Row::raw,
    static OWA, OWA_COUNTERS;
    gauge "owa_current_unique_users", "owa", 21247, "users", "Unique users currently logged on to Outlook Web App":
        "logged-in" = "Current Unique Users";
    rate "owa_requests_total", "owa", 21246, "requests/s", "Requests handled by Outlook Web App.":
        "handled" = "Requests/sec";
}

counter_charts! {
    type_id: "exchange", contexts: "exchange.", rates: Row::raw, gauges: Row::raw,
    static ACTIVE_SYNC, ACTIVE_SYNC_COUNTERS;
    gauge "activesync_ping_cmds_pending", "sync", 21237, "commands", "Ping commands pending in queue.":
        "pending" = "Ping Commands Pending";
    rate "activesync_sync_cmds", "sync", 21239, "commands/s", "Sync commands processed.":
        "processed" = "Sync Commands/sec";
    rate "activesync_requests", "sync", 21238, "requests/s", "HTTP requests received from ASP.NET.":
        "received" = "Requests/sec";
}

counter_charts! {
    type_id: "exchange", contexts: "exchange.", rates: Row::raw, gauges: Row::raw,
    static AUTODISCOVER, AUTODISCOVER_COUNTERS;
    rate "autodiscover_requests", "requests", 21259, "requests/s", "Autodiscover service requests processed.":
        "processed" = "Requests/sec";
}

counter_charts! {
    type_id: "exchange", contexts: "exchange.", rates: Row::raw, gauges: Row::raw,
    static AVAILABILITY, AVAILABILITY_COUNTERS;
    rate "avail_service_requests", "requests", 21260, "requests/s", "Requests serviced.":
        "serviced" = "Availability Requests (sec)";
}

counter_charts! {
    type_id: "exchange", contexts: "exchange.", rates: Row::raw, gauges: Row::raw,
    static MAPI_HTTP, MAPI_HTTP_COUNTERS;
    gauge "mapihttp_emsmdb_active_user_count", "mapihttp", 21269, "users", "Unique MAPI HTTP EMSMDB users active in the last 2 minutes.":
        "active" = "Active User Count";
}

counter_charts! {
    type_id: "exchange", contexts: "exchange.", rates: Row::raw, gauges: Row::raw,
    static RPC, RPC_COUNTERS;
    gauge "rpc_avg_latency", "rpc", 21241, "seconds", "Average latency.":
        "latency" = "RPC Averaged Latency" * 1 / 1000;
    gauge "rpc_requests_total" in "rpc_requests", "rpc", 21244, "requests", "Clients requests currently being processed.":
        "processed" = "RPC Requests";
    gauge "rpc_active_user", "rpc", 21240, "users", "Active unique users in the last 2 minutes.":
        "active" = "Active User Count";
    gauge "rpc_connection", "rpc", 21242, "connections", "Client connections.":
        "connections" = "Connection Count";
    rate "rpc_operations", "rpc", 21243, "operations/s", "RPC operations.":
        "operations" = "RPC Operations/sec";
    gauge "rpc_user" in "rpc_user_count", "rpc", 21245, "users", "RPC users.":
        "users" = "User Count";
}

/// Two entries of one name are one chart, for two types that its counter can have: only one of them finds its type.
pub(super) static AD_ACCESS: [Metric; 10] = [
    metric!(
        "ldap_read_time_sec",
        "ldap_read_time_sec",
        "ad_access",
        21261,
        "seconds",
        "Time to send an LDAP read request and receive a response.",
        [dim("read")
            .scale(1, 1_000_000)
            .absolute(get!(ldap_time, "LDAP Read Time")),]
    ),
    metric!(
        "ldap_read_operations_total",
        "ldap_read_operations_total",
        "ad_access",
        21264,
        "operations/s",
        "LDAP read operations.",
        [dim("operations").incremental(get!(ldap_operations, "LDAP Read Time")),]
    ),
    metric!(
        "ldap_search_time_sec",
        "ldap_search_time_sec",
        "ad_access",
        21262,
        "seconds",
        "Time to send an LDAP search request and receive a response.",
        [dim("search")
            .scale(1, 1_000_000)
            .absolute(get!(ldap_time, "LDAP Search Time")),]
    ),
    metric!(
        "ldap_search_operations_total",
        "ldap_search_operations_total",
        "ad_access",
        21265,
        "operations/s",
        "LDAP search operations.",
        [dim("operations").incremental(get!(ldap_operations, "LDAP Search Time")),]
    ),
    metric!(
        "ldap_write_time_sec",
        "ldap_write_time_sec",
        "ad_access",
        21263,
        "seconds",
        "Time to send an LDAP add, modify, or delete request and receive a response.",
        [dim("write")
            .scale(1, 1_000_000)
            .absolute(get!(ldap_time, "LDAP Write Time")),]
    ),
    metric!(
        "ldap_write_operations_total",
        "ldap_write_operations_total",
        "ad_access",
        21266,
        "operations/s",
        "LDAP write operations.",
        [dim("operations").incremental(get!(ldap_operations, "LDAP Write Time")),]
    ),
    metric!(
        "ldap_timeout_errors_total",
        "ldap_timeout_errors_total",
        "ad_access",
        21267,
        "errors/s",
        "LDAP timeout errors.",
        [dim("timeouts").incremental(get!(running_count, "LDAP Timeout Errors/sec")),]
    ),
    metric!(
        "ldap_timeout_errors_total",
        "ldap_timeout_errors_total",
        "ad_access",
        21267,
        "errors/s",
        "LDAP timeout errors.",
        [dim("timeouts").absolute(get!(own_rate, "LDAP Timeout Errors/sec")),]
    ),
    metric!(
        "ldap_long_running_ops_per_sec",
        "ldap_long_running_ops_per_sec",
        "ad_access",
        21268,
        "operations/s",
        "Long running LDAP operations.",
        [dim("operations").incremental(get!(running_count, "Long Running LDAP Operations/min")),]
    ),
    metric!(
        "ldap_long_running_ops_per_sec",
        "ldap_long_running_ops_per_sec",
        "ad_access",
        21268,
        "operations/s",
        "Long running LDAP operations.",
        [dim("operations")
            .scale(1, 60)
            .absolute(get!(own_rate, "Long Running LDAP Operations/min")),]
    ),
];

pub(super) static HTTP_PROXY: [Metric; 6] = [
    metric!(
        "avg_auth_latency",
        "http_proxy_avg_auth_latency",
        "proxy",
        21253,
        "seconds",
        "Average time spent authenticating CAS requests.",
        [dim("latency")
            .scale(1, 1000)
            .absolute(raw!("Average Authentication Latency")),]
    ),
    metric!(
        "avg_cas_processing_latency_sec",
        "http_proxy_avg_cas_processing_latency_sec",
        "proxy",
        21254,
        "seconds",
        "Average latency (sec) of CAS processing time.",
        [dim("latency")
            .scale(1, 1000)
            .absolute(raw!("Average ClientAccess Server Processing Latency")),]
    ),
    metric!(
        "mailbox_proxy_failure_rate",
        "http_proxy_mailbox_proxy_failure_rate",
        "proxy",
        21255,
        "percentage",
        "Percentage of failures between this CAS and MBX servers.",
        [dim("failures").absolute(raw!("Mailbox Server Proxy Failure Rate")),]
    ),
    metric!(
        "mailbox_server_locator_avg_latency_sec",
        "http_proxy_mailbox_server_locator_avg_latency_sec",
        "proxy",
        21256,
        "seconds",
        "Average latency of MailboxServerLocator web service calls.",
        [dim("latency").scale(1, 1000).absolute(raw!(
            "MailboxServerLocator Average Latency (Moving Average)"
        )),]
    ),
    metric!(
        "outstanding_proxy_requests",
        "http_proxy_outstanding_proxy_requests",
        "proxy",
        21257,
        "requests",
        "Concurrent outstanding proxy requests.",
        [dim("requests").absolute(raw!("Outstanding Proxy Requests")),]
    ),
    metric!(
        "requests_total",
        "http_proxy_requests",
        "proxy",
        21258,
        "requests/s",
        "Number of proxy requests processed each second.",
        [dim("requests").incremental(raw!("Proxy Requests/Sec")),]
    ),
];

pub(super) static WORKLOADS: [Metric; 5] = [
    metric!(
        "tasks",
        "workload_active_tasks",
        "workload",
        21248,
        "tasks",
        "Workload active tasks.",
        [dim("active").absolute(raw!("ActiveTasks")),]
    ),
    metric!(
        "completed_tasks",
        "workload_completed_tasks",
        "workload",
        21249,
        "tasks/s",
        "Workload completed tasks.",
        [dim("completed").incremental(raw!("CompletedTasks")),]
    ),
    metric!(
        "queued_tasks",
        "workload_queued_tasks",
        "workload",
        21250,
        "tasks",
        "Workload queued tasks.",
        [dim("queued").absolute(raw!("QueuedTasks")),]
    ),
    metric!(
        "yielded_tasks",
        "workload_yielded_tasks",
        "workload",
        21251,
        "tasks/s",
        "Workload yielded tasks.",
        [dim("yielded").incremental(raw!("YieldedTasks")),]
    ),
    metric!(
        "activity_status",
        "workload_activity_status",
        "workload",
        21252,
        "status",
        "Workload activity status.",
        [
            dim("active").absolute(get!(is_set, "Active")),
            dim("paused").absolute(get!(is_clear, "Active")),
        ]
    ),
];

pub(super) static QUEUES: [Metric; 19] = [
    metric!(
        "active_mailbox_delivery",
        "transport_queues_active_mail_box_delivery",
        "queue",
        21229,
        "messages",
        "Active Mailbox Delivery Queue length.",
        [dim("active").absolute(raw!("Active Mailbox Delivery Queue Length")),]
    ),
    metric!(
        "external_active_remote_delivery",
        "transport_queues_external_active_remote_delivery",
        "queue",
        21230,
        "messages",
        "External Active Remote Delivery Queue length.",
        [dim("active").absolute(raw!("External Active Remote Delivery Queue Length")),]
    ),
    metric!(
        "external_largest_delivery",
        "transport_queues_external_largest_delivery",
        "queue",
        21231,
        "messages",
        "External Largest Delivery Queue length.",
        [dim("largest").absolute(raw!("External Largest Delivery Queue Length")),]
    ),
    metric!(
        "internal_active_remote_delivery",
        "transport_queues_internal_active_remote_delivery",
        "queue",
        21232,
        "messages",
        "Internal Active Remote Delivery Queue length.",
        [dim("active").absolute(raw!("Internal Active Remote Delivery Queue Length")),]
    ),
    metric!(
        "internal_largest_delivery",
        "transport_queues_internal_largest_delivery",
        "queue",
        21233,
        "messages",
        "Internal Largest Delivery Queue length.",
        [dim("largest").absolute(raw!("Internal Largest Delivery Queue Length")),]
    ),
    metric!(
        "retry_mailbox_delivery",
        "transport_queues_retry_mailbox_delivery",
        "queue",
        21234,
        "messages",
        "Retry Mailbox Delivery Queue length.",
        [dim("retry").absolute(raw!("Retry Mailbox Delivery Queue Length")),]
    ),
    metric!(
        "unreachable",
        "transport_queues_unreachable",
        "queue",
        21235,
        "messages",
        "Unreachable Queue length.",
        [dim("unreachable").absolute(raw!("Unreachable Queue Length")),]
    ),
    metric!(
        "poison",
        "transport_queues_poison",
        "queue",
        21236,
        "messages",
        "Poison Queue Length.",
        [dim("poison").absolute(raw!("Poison Queue Length")),]
    ),
    metric!(
        "messages_queued_for_delivery_total",
        "transport_queues_messages_queued_for_delivery_total",
        "queue",
        21270,
        "messages/s",
        "Messages queued for delivery.",
        [dim("queued").incremental(raw!("Messages Queued For Delivery Total")),]
    ),
    metric!(
        "messages_submitted_total",
        "transport_queues_messages_submitted_total",
        "queue",
        21271,
        "messages/s",
        "Messages submitted.",
        [dim("submitted").incremental(raw!("Messages Submitted Total")),]
    ),
    metric!(
        "messages_delayed_total",
        "transport_queues_messages_delayed_total",
        "queue",
        21272,
        "messages/s",
        "Messages delayed.",
        [dim("delayed").incremental(raw!("Messages Delayed Total")),]
    ),
    metric!(
        "messages_completed_delivery_total",
        "transport_queues_messages_completed_delivery_total",
        "queue",
        21273,
        "messages/s",
        "Messages completed delivery.",
        [dim("delivered").incremental(raw!("Messages Completed Delivery Total")),]
    ),
    metric!(
        "aggregate_shadow_queue_length",
        "transport_queues_aggregate_shadow_queue_length",
        "queue",
        21274,
        "messages",
        "Current number of messages in shadow queues.",
        [dim("queued").absolute(raw!("Aggregate Shadow Queue Length")),]
    ),
    metric!(
        "submission_queue_length",
        "transport_queues_submission_queue_length",
        "queue",
        21275,
        "messages",
        "Submission Queue Length.",
        [dim("queued").absolute(raw!("Submission Queue Length")),]
    ),
    metric!(
        "delay_queue_length",
        "transport_queues_delay_queue_length",
        "queue",
        21276,
        "messages",
        "Delay Queue Length.",
        [dim("queued").absolute(raw!("Delay Queue Length")),]
    ),
    metric!(
        "items_completed_delivery_total",
        "transport_queues_items_completed_delivery_total",
        "queue",
        21277,
        "items/s",
        "Items completed delivery.",
        [dim("completed").incremental(raw!("Items Completed Delivery Total")),]
    ),
    metric!(
        "items_queued_for_delivery_expired_total",
        "transport_queues_items_queued_for_delivery_expired_total",
        "queue",
        21278,
        "items/s",
        "Items queued for delivery that expired.",
        [dim("expired").incremental(raw!("Items Queued For Delivery Expired Total")),]
    ),
    metric!(
        "items_queued_for_delivery_total",
        "transport_queues_items_queued_for_delivery_total",
        "queue",
        21279,
        "items/s",
        "Items queued for delivery.",
        [dim("queued").incremental(raw!("Items Queued For Delivery Total")),]
    ),
    metric!(
        "items_resubmitted_total",
        "transport_queues_items_resubmitted_total",
        "queue",
        21280,
        "items/s",
        "Items resubmitted.",
        [dim("resubmitted").incremental(raw!("Items Resubmitted Total")),]
    ),
];
