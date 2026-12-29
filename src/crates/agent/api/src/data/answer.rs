// SPDX-License-Identifier: GPL-3.0-or-later
//! From the result of a query to the HTTP answer. C: `data_query_execute()`.

use std::sync::Arc;
use std::time::Instant;

use nd_base::{ChartType, Seconds};
use nd_http::ContentType;
use nd_text::JsonWriter;

use super::request::DataRequest;
use super::result::{AnswerOptions as _, Instance, Options, Table};
use super::rows::What;
use super::{json2, rows, text, wrap1, wrap2};
use crate::host::Host;
use crate::names::Format;
use crate::reply::Reply;
use crate::{ApiError, Watch};

/// The versions of what Cloud and the dashboard keep, so that they know when to ask again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Versions {
    pub nodes_hard_hash: u64,
    pub contexts_hard_hash: u64,
    pub contexts_soft_hash: u64,
    pub alerts_hard_hash: u64,
    pub alerts_soft_hash: u64,
}

/// When the parts of the work began.
#[derive(Clone, Copy, Debug)]
pub struct Timings {
    pub received: Instant,
    /// The metrics are selected.
    pub prepared: Instant,
    /// The engine is done.
    pub executed: Instant,
}

/// What the answer says about one metric of the input of the query, besides what the result has.
#[derive(Clone, Debug)]
pub struct MetricInfo {
    pub instance: Arc<Instance>,
    pub id: Arc<str>,
    pub name: Arc<str>,
    /// The time its data covers; `last` is 0 while it is being collected.
    pub first: Seconds,
    pub last: Seconds,
    pub last_value: Option<f64>,
    /// The alerts of its instance with their value and units, for `detailed`.
    pub alerts: Arc<[AlertInfo]>,
}

#[derive(Clone, Debug)]
pub struct AlertInfo {
    pub name: String,
    pub status: &'static str,
    pub value: f64,
    pub units: String,
}

/// Everything an answer is made of.
pub struct Answer<'a> {
    pub request: &'a DataRequest,
    pub table: &'a Table,
    /// The input of the query, as [`Table::metrics`] and [`super::result::Column::source`] index it. Used in v1 and for
    /// `details`; may be empty otherwise.
    pub metrics: &'a [MetricInfo],
    /// v1: the node of the request.
    pub host: &'a Host,
    pub agent: &'a Host,
    /// v1: the name of the chart, when the request was for one by its id or name.
    pub chart: Option<&'a str>,
    /// Of the first context.
    pub chart_type: Option<ChartType>,
    pub versions: Versions,
    pub now: Seconds,
    pub timings: Timings,
    pub watch: Watch<'a>,
}

impl Answer<'_> {
    pub(super) fn id(&self) -> String {
        self.request.id(&self.host.hostname, self.chart)
    }
}

/// The answer in the format of the request.
/// Fails when the watch says that nobody can have it.
pub fn write(answer: Answer<'_>) -> Result<Reply, ApiError> {
    let reply = written(&answer);
    answer.watch.finish(reply)
}

fn written(answer: &Answer<'_>) -> Reply {
    let watch = &answer.watch;
    let (request, table) = (answer.request, answer.table);
    let format = request.format;
    let wrap = format == Format::Json2 || table.options.contains(Options::JSON_WRAP);

    let mut body = if wrap {
        wrapped(answer)
    } else {
        match format {
            Format::Ssv => text::ssv(table, b' ', watch).0,
            Format::SsvComma => text::ssv(table, b',', watch).0,
            Format::Array => [b"[", text::ssv(table, b',', watch).0.as_slice(), b"]"].concat(),
            Format::DataTable | Format::DataSource => rows::datatable(table, watch),
            Format::Json | Format::Json2 | Format::JsonP => rows::json(table, What::Values, watch),
            _ => text::csv(table, format, false, watch),
        }
    };
    let script = request.jsonp.around(format, answer.now);
    let content_type = if script.is_none() && wrap {
        ContentType::Json
    } else {
        format.content_type()
    };
    if let Some((before, after)) = script {
        body = [before.as_bytes(), &body, after.as_bytes()].concat();
    }

    let mut reply = Reply::new(content_type, body).cacheable(!table.window.relative);
    if let Some(name) = request.jsonp.filename() {
        reply = reply.header(
            "Content-Disposition",
            &format!("attachment; filename=\"{name}\""),
        );
    }
    reply
}

fn wrapped(answer: &Answer<'_>) -> Vec<u8> {
    let (table, watch) = (answer.table, &answer.watch);
    let (mut min, mut max) = (table.min, table.max);
    let mut json = wrap2::writer(table.options);
    if table.group_by.is_none() {
        wrap1::begin(&mut json, answer);
    } else {
        wrap2::begin(&mut json, answer);
    }

    let raw = |json: &mut JsonWriter, key: &str, bytes: Vec<u8>| {
        json.member_add_key_only(key);
        json.raw(bytes);
    };
    match answer.request.format {
        Format::Json2 => json2::write(&mut json, table, watch),
        format @ (Format::Ssv | Format::SsvComma | Format::Array) => {
            let separator = if format == Format::Ssv { b' ' } else { b',' };
            let (text, low, high) = text::ssv(table, separator, watch);
            (min, max) = (low, high);
            if format == Format::Array {
                raw(&mut json, "result", [b"[", text.as_slice(), b"]"].concat());
            } else {
                json.member_add_string("result", text);
            }
        }
        Format::DataTable | Format::DataSource => {
            raw(&mut json, "result", rows::datatable(table, watch))
        }
        Format::CsvJsonArray => raw(
            &mut json,
            "result",
            text::csv(table, Format::CsvJsonArray, true, watch),
        ),
        format @ (Format::Json | Format::JsonP) => {
            raw(&mut json, "result", rows::json(table, What::Values, watch));
            if format == Format::Json && table.options.contains(Options::ANOMALY_RATES) {
                raw(
                    &mut json,
                    "anomaly_rates",
                    rows::json(table, What::AnomalyRates, watch),
                );
            }
        }
        format => json.member_add_string("result", text::csv(table, format, true, watch)),
    }

    if table.group_by.is_none() {
        wrap1::end(&mut json, answer, min, max);
    } else {
        wrap2::end(&mut json, answer, min, max);
    }
    json.finalize()
}
