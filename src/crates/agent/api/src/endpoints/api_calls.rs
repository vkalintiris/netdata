// SPDX-License-Identifier: GPL-3.0-or-later
//! The function `netdata-api-calls`: the API requests that run and the last ones that finished, as a table.
//! C: `progress_function_result()`.

use std::sync::Arc;

use nd_functions::{Access, Definition, HostFunctions, Origin, Reply, local};
use nd_text::JsonWriter;
use nd_text::fields::{
    Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
    FieldVisual, add_field, finalize_with_expiry, table_begin,
};

use super::pretty;
use crate::access;
use crate::transactions::{Transaction, Transactions};

const HELP: &str = "Monitors active and recent Netdata API requests with transaction details, \
                    duration, and response sizes.";

/// Registers the function on the functions of the agent itself. `false` when they are closed.
pub fn register_api_calls(
    functions: &HostFunctions,
    hostname: String,
    transactions: Arc<Transactions>,
) -> bool {
    let definition = Definition {
        name: b"netdata-api-calls",
        help: HELP.as_bytes(),
        tags: b"top",
        timeout_s: 10,
        priority: 101,
        version: 0,
        access: Access(access::SIGNED_ID | access::SAME_SPACE | access::SENSITIVE_DATA),
    };
    let provider = local(move |_| table(&hostname, &transactions.list()));
    functions.register(Origin::Daemon, definition, provider)
}

/// The largest values, which fill the bars of the table.
#[derive(Default)]
struct Largest {
    duration: u64,
    size: u64,
    sent: u64,
}

fn table(hostname: &str, transactions: &[Transaction]) -> Reply {
    let now = nd_base::now_us();
    let mut largest = Largest::default();
    let mut json = pretty();
    table_begin(&mut json, Some(hostname), 1, HELP);
    json.member_add_array("data");
    for t in transactions {
        row(&mut json, t, now, &mut largest);
    }
    json.array_close();
    columns(&mut json, &largest);
    json.member_add_string("default_sort_column", "Started");
    let expires = (now / 1_000_000) as i64 + 1;
    let mut reply = Reply::json(200, finalize_with_expiry(json, expires));
    reply.expires = expires;
    reply
}

fn row(json: &mut JsonWriter, t: &Transaction, now: u64, largest: &mut Largest) {
    let duration = match t.finished {
        Some(f) => u64::try_from(f.duration.as_micros()).unwrap_or(u64::MAX),
        None => now.saturating_sub(t.started),
    };
    largest.duration = largest.duration.max(duration);

    json.add_array_item_array();
    json.add_array_item_uuid_compact(Some(t.id.as_bytes()));
    json.add_array_item_uint64(t.started);
    json.add_array_item_string(t.method.name());
    json.add_array_item_string(&t.query);
    json.add_array_item_string(match (t.client.as_str(), t.from_cloud) {
        ("", true) => "ACLK",
        ("", false) => "unknown",
        (client, _) => client,
    });
    if t.finished.is_some() {
        json.add_array_item_string("finished");
        json.add_array_item_string("100.00 %");
    } else {
        json.add_array_item_string("in-progress");
        if t.all > 0 {
            let percent = t.done as f64 * 100.0 / t.all as f64;
            json.add_array_item_string(format!("{percent:.2} %"));
        } else {
            json.add_array_item_string(t.done.to_string());
        }
    }
    json.add_array_item_double(duration as f64 / 1000.0);

    let severity = match t.finished {
        Some(f) => {
            largest.size = largest.size.max(f.size as u64);
            largest.sent = largest.sent.max(f.sent as u64);
            json.add_array_item_uint64(f.code.into());
            json.add_array_item_uint64(f.size as u64);
            json.add_array_item_uint64(f.sent as u64);
            match f.code {
                304 | 409 | 499 => "debug",
                500..=599 => "critical",
                400..=499 => "warning",
                300..=399 => "notice",
                _ => "normal",
            }
        }
        None => {
            for _ in 0..3 {
                json.add_array_item_null();
            }
            "notice"
        }
    };
    json.add_array_item_object();
    json.member_add_string("severity", severity);
    json.object_close();
    json.array_close();
}

fn columns(json: &mut JsonWriter, largest: &Largest) {
    use FieldSummary as Summary;
    use FieldType as Type;

    let visible = FieldOptions {
        visible: true,
        ..FieldOptions::default()
    };
    let down = FieldSort {
        descending: true,
        fixed: false,
    };
    let text = Field {
        kind: Type::String,
        summary: Summary::Count,
        options: visible,
        ..Field::default()
    };
    let picked = Field {
        filter: FieldFilter::Multiselect,
        ..text
    };
    let bytes = Field {
        kind: Type::Integer,
        units: Some("bytes"),
        sort: down,
        summary: Summary::Sum,
        filter: FieldFilter::Range,
        ..Field::default()
    };
    let fields = [
        Field {
            key: "Transaction",
            name: "Transaction ID",
            options: FieldOptions {
                unique_key: true,
                ..visible
            },
            ..text
        },
        Field {
            key: "Started",
            name: "Query Start Timestamp",
            kind: Type::Timestamp,
            transform: FieldTransform::DatetimeUsec,
            sort: down,
            summary: Summary::Max,
            ..text
        },
        Field {
            key: "Method",
            name: "Request Method",
            ..picked
        },
        Field {
            key: "Query",
            name: "Query",
            options: FieldOptions {
                full_width: true,
                wrap: true,
                ..visible
            },
            ..text
        },
        Field {
            key: "Client",
            name: "Client",
            ..picked
        },
        Field {
            key: "Status",
            name: "Query Status",
            ..picked
        },
        Field {
            key: "Progress",
            name: "Query Progress",
            sort: down,
            ..text
        },
        Field {
            key: "Duration",
            name: "Query Duration",
            kind: Type::Duration,
            transform: FieldTransform::DurationSeconds,
            decimal_points: 2,
            units: Some("ms"),
            max: Some(largest.duration as f64 / 1000.0),
            sort: down,
            summary: Summary::Max,
            filter: FieldFilter::Range,
            ..text
        },
        Field {
            key: "Response",
            name: "Query Response Code",
            kind: Type::Integer,
            sort: down,
            ..picked
        },
        Field {
            key: "Size",
            name: "Query Response Size",
            max: Some(largest.size as f64),
            ..bytes
        },
        Field {
            key: "Sent",
            name: "Query Response Final Size",
            max: Some(largest.sent as f64),
            ..bytes
        },
        Field {
            key: "rowOptions",
            name: "rowOptions",
            visual: FieldVisual::RowOptions,
            sort: FieldSort {
                descending: false,
                fixed: true,
            },
            summary: Summary::Count,
            options: FieldOptions {
                dummy: true,
                ..FieldOptions::default()
            },
            ..Field::default()
        },
    ];
    json.member_add_object("columns");
    for (index, field) in fields.iter().enumerate() {
        add_field(json, index, field);
    }
    json.object_close();
}
