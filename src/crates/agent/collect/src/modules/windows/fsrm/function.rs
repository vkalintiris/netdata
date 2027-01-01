// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `fsrm-quotas`: the quotas that the module read last, as a table.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use nd_text::{
    JsonOptions, JsonWriter,
    fields::{
        Field, FieldFilter, FieldOptions, FieldSort, FieldSummary, FieldTransform, FieldType,
        FieldVisual, finalize_with_expiry, table_begin,
    },
};

use super::Quota;
use crate::function_table::{columns, text_column};

const HELP: &str =
    "Shows Windows File Server Resource Manager quotas with usage, limits and state.";

struct Read {
    at: Instant,
    /// Seconds between the samples of the module.
    every: u32,
    quotas: Vec<Quota>,
}

/// The quotas of the last sample that succeeded.
#[derive(Default)]
pub struct Published(Mutex<Option<Read>>);

const SHOWN: FieldOptions = FieldOptions {
    visible: true,
    sticky: false,
    unique_key: false,
    full_width: false,
    wrap: false,
    dummy: false,
    expanded_filter: false,
};
const HIDDEN: FieldOptions = FieldOptions {
    visible: false,
    ..SHOWN
};

fn bytes<'a>(
    key: &'a str,
    name: &'a str,
    summary: FieldSummary,
    options: FieldOptions,
) -> Field<'a> {
    Field {
        key,
        name,
        kind: FieldType::Integer,
        visual: FieldVisual::Value,
        transform: FieldTransform::Number,
        units: Some("bytes"),
        summary,
        filter: FieldFilter::None,
        options,
        ..Field::default()
    }
}

fn fields() -> [Field<'static>; 10] {
    let path = FieldOptions {
        unique_key: true,
        sticky: true,
        ..SHOWN
    };
    let description = FieldOptions {
        full_width: true,
        wrap: true,
        ..SHOWN
    };
    let percent = Field {
        key: "Used%",
        name: "Usage as a percentage of the quota size",
        kind: FieldType::BarWithInteger,
        visual: FieldVisual::Bar,
        transform: FieldTransform::Number,
        decimal_points: 2,
        units: Some("%"),
        max: Some(100.0),
        sort: FieldSort {
            descending: true,
            fixed: false,
        },
        summary: FieldSummary::Max,
        filter: FieldFilter::Range,
        options: SHOWN,
        ..Field::default()
    };
    [
        text_column("Path", "Quota path", path),
        text_column("Template", "Quota template", SHOWN),
        Field {
            filter: FieldFilter::None,
            ..text_column("Description", "Quota description", description)
        },
        bytes(
            "Used",
            "Disk space charged to the quota",
            FieldSummary::Sum,
            SHOWN,
        ),
        bytes("Limit", "Quota size", FieldSummary::Sum, SHOWN),
        bytes(
            "Peak",
            "Highest usage charged to the quota",
            FieldSummary::Max,
            HIDDEN,
        ),
        percent,
        text_column("SoftLimit", "Soft limit (yes) or hard limit (no)", SHOWN),
        text_column("Disabled", "Quota is disabled", SHOWN),
        text_column(
            "MatchesTemplate",
            "Quota properties match its template",
            HIDDEN,
        ),
    ]
}

fn add_row(json: &mut JsonWriter, quota: &Quota) {
    json.add_array_item_array();
    for text in [&quota.path, &quota.template, &quota.description] {
        json.add_array_item_string(text);
    }
    for bytes in [quota.usage, quota.size, quota.peak] {
        match bytes {
            Some(bytes) => json.add_array_item_uint64(bytes),
            None => json.add_array_item_null(),
        }
    }
    let percent = match (quota.usage, quota.size) {
        (Some(used), Some(size)) if size > 0 => used as f64 * 100.0 / size as f64,
        _ => f64::NAN,
    };
    json.add_array_item_double(percent);
    for flag in [quota.soft_limit, quota.disabled, quota.matches_template] {
        json.add_array_item_string_opt(flag.map(|on| if on { "yes" } else { "no" }));
    }
    json.array_close();
}

impl Published {
    pub(super) fn put(&self, every: u32, quotas: Vec<Quota>) {
        *nd_base::lock(&self.0) = Some(Read {
            at: Instant::now(),
            every,
            quotas,
        });
    }

    /// The answer of the Function, with `now` in seconds since the epoch. None when the quotas are older than three
    /// samples, or there are none.
    pub(super) fn table(&self, hostname: &str, now: i64, at: Instant) -> Option<Vec<u8>> {
        let read = nd_base::lock(&self.0);
        let read = read.as_ref()?;
        let age = at.saturating_duration_since(read.at);
        if age > Duration::from_secs(u64::from(read.every) * 3) {
            return None;
        }
        let mut json = JsonWriter::new(JsonOptions::default());
        table_begin(&mut json, Some(hostname), read.every.into(), HELP);
        json.member_add_array("data");
        for quota in &read.quotas {
            add_row(&mut json, quota);
        }
        json.array_close();
        columns(&mut json, &fields());
        json.member_add_string("default_sort_column", "Used%");
        Some(finalize_with_expiry(json, now + i64::from(read.every)))
    }
}

/// Offers the Function on the host, when the module is on.
#[cfg(windows)]
pub(in crate::modules::windows) fn register(
    setup: &std::sync::Arc<crate::Setup>,
    functions: &nd_functions::HostFunctions,
    hostname: &str,
) {
    use nd_functions::{Access, Definition, Origin, Reply, access_from_name, local, status};

    if !super::MODULE.is_on(&*setup.options) {
        return;
    }
    let (setup, hostname) = (setup.clone(), hostname.to_owned());
    let provider = local(move |_| {
        let quotas = &setup.shared.fsrm_quotas;
        match quotas.table(&hostname, nd_base::now_s(), Instant::now()) {
            Some(table) => Reply::json(status::OK, table),
            None => Reply::error(status::SERVICE_UNAVAILABLE, "no recent FSRM quota data"),
        }
    });
    let access = access_from_name("signed-in").0 | access_from_name("same-space").0;
    let definition = Definition {
        name: b"fsrm-quotas",
        help: HELP.as_bytes(),
        tags: b"top",
        timeout_s: 10,
        access: Access(access),
        ..Definition::default()
    };
    functions.register(Origin::Daemon, definition, provider);
}
