// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines the daemon writes, byte for byte as C writes them. Each function appends to a buffer.
//!
//! Nothing is escaped: ids, names and texts must already be sanitized, as the C daemon does when they enter it.
//! A quote or newline in one would end its word or its line.

use std::io::Write as _;

use nd_base::{Algorithm, ChartType, SnFlags};

use crate::command::{Access, ChartOptions, EMPTY_SLOT, JsonKind, ValueType};
use crate::number::{self, Encoding};

/// The number encodings of a stream, from what the peer can parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Encodings {
    pub integers: Encoding,
    pub doubles: Encoding,
}

impl Encodings {
    /// For chart definitions and live data: base64, else hex integers and decimal doubles.
    pub const fn metrics(ieee754: bool) -> Self {
        if ieee754 {
            Self {
                integers: Encoding::Base64,
                doubles: Encoding::Base64,
            }
        } else {
            Self {
                integers: Encoding::Hex,
                doubles: Encoding::Decimal,
            }
        }
    }

    /// For replication replies, which fall back to decimal for everything.
    pub const fn replication(ieee754: bool) -> Self {
        if ieee754 {
            Self::metrics(true)
        } else {
            Self {
                integers: Encoding::Decimal,
                doubles: Encoding::Decimal,
            }
        }
    }
}

/// One number word of a data line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value<'a> {
    /// Copied as received, when both peers parse the same encodings.
    Raw(&'a [u8]),
    Unsigned(u64),
    Signed(i64),
    Double(f64),
    /// `#`: the same as the previous number on the line.
    Same,
}

#[inline]
fn value(out: &mut Vec<u8>, encodings: Encodings, v: Value<'_>) {
    match v {
        Value::Raw(raw) => out.extend_from_slice(raw),
        Value::Unsigned(n) => number::push_u64(out, encodings.integers, n),
        Value::Signed(n) => number::push_i64(out, encodings.integers, n),
        Value::Double(n) => number::push_f64(out, encodings.doubles, n),
        Value::Same => out.push(b'#'),
    }
}

#[inline]
fn slot_word(out: &mut Vec<u8>, encodings: Encodings, slot: Option<u32>) {
    if let Some(slot) = slot {
        out.extend_from_slice(b" SLOT:");
        number::push_u64(out, encodings.integers, u64::from(slot));
    }
}

/// `head[ SLOT:n] 'id'`, the start of the data lines. Slots are written only for peers that have them.
#[inline]
fn head(
    out: &mut Vec<u8>,
    keyword: &str,
    encodings: Encodings,
    slot: Option<u32>,
    id: &[u8],
    quote: u8,
) {
    out.extend_from_slice(keyword.as_bytes());
    slot_word(out, encodings, slot);
    out.push(b' ');
    out.push(quote);
    out.extend_from_slice(id);
    out.push(quote);
}

#[inline]
fn spaced(out: &mut Vec<u8>, encodings: Encodings, v: Value<'_>) {
    out.push(b' ');
    value(out, encodings, v);
}

/// Space separated words, each between double quotes.
fn quoted(out: &mut Vec<u8>, words: &[&[u8]]) {
    for word in words {
        out.extend_from_slice(b" \"");
        out.extend_from_slice(word);
        out.push(b'"');
    }
}

/// Writing to a `Vec` cannot fail.
macro_rules! append {
    ($out:expr, $($arg:tt)*) => {
        let _ = write!($out, $($arg)*);
    };
}

/// A chart definition.
#[derive(Clone, Copy, Debug)]
pub struct ChartDefinition<'a> {
    pub id: &'a [u8],
    /// Without the `type.` prefix; empty when it equals the id.
    pub name: &'a [u8],
    pub title: &'a [u8],
    pub units: &'a [u8],
    pub family: &'a [u8],
    pub context: &'a [u8],
    pub chart_type: ChartType,
    pub priority: i32,
    pub update_every: i32,
    pub options: ChartOptions,
    pub plugin: &'a [u8],
    pub module: &'a [u8],
}

/// `CHART`.
pub fn chart(out: &mut Vec<u8>, encodings: Encodings, slot: Option<u32>, c: &ChartDefinition<'_>) {
    out.extend_from_slice(b"CHART");
    slot_word(out, encodings, slot);
    quoted(
        out,
        &[
            c.id,
            c.name,
            c.title,
            c.units,
            c.family,
            c.context,
            c.chart_type.name().as_bytes(),
        ],
    );
    let flag = |on: bool, name: &'static str| if on { name } else { "" };
    append!(
        out,
        " {} {} \"{} {} {}\"",
        c.priority,
        c.update_every,
        flag(c.options.obsolete, "obsolete"),
        flag(c.options.store_first, "store_first"),
        flag(c.options.hidden, "hidden")
    );
    quoted(out, &[c.plugin, c.module]);
    out.push(b'\n');
}

/// A dimension definition.
#[derive(Clone, Copy, Debug)]
pub struct DimensionDefinition<'a> {
    pub id: &'a [u8],
    pub name: &'a [u8],
    pub algorithm: Algorithm,
    pub multiplier: i32,
    pub divisor: i32,
    pub obsolete: bool,
    pub hidden: bool,
    pub no_reset_detection: bool,
    pub value_type: ValueType,
}

/// `DIMENSION`.
pub fn dimension(
    out: &mut Vec<u8>,
    encodings: Encodings,
    slot: Option<u32>,
    d: &DimensionDefinition<'_>,
) {
    out.extend_from_slice(b"DIMENSION");
    slot_word(out, encodings, slot);
    quoted(out, &[d.id, d.name, d.algorithm.name().as_bytes()]);
    let flag = |on: bool, name: &'static str| if on { name } else { "" };
    append!(
        out,
        " {} {} \"{} {} {} {}\"\n",
        d.multiplier,
        d.divisor,
        flag(d.obsolete, "obsolete"),
        flag(d.hidden, "hidden"),
        flag(d.no_reset_detection, "noreset"),
        match d.value_type {
            ValueType::Float => "type=float",
            ValueType::Int => "type=int",
        }
    );
}

/// `CLABEL`. `source` is the label source without the daemon's internal bits.
pub fn chart_label(out: &mut Vec<u8>, name: &[u8], value: &[u8], source: u32) {
    out.extend_from_slice(b"CLABEL");
    quoted(out, &[name, value]);
    append!(out, " {source}\n");
}

/// `CLABEL_COMMIT`.
pub fn chart_label_commit(out: &mut Vec<u8>) {
    out.extend_from_slice(b"CLABEL_COMMIT\n");
}

/// `CHART_DEFINITION_END`.
pub fn chart_definition_end(out: &mut Vec<u8>, first_entry: i64, last_entry: i64, now: i64) {
    append!(
        out,
        "CHART_DEFINITION_END {} {} {}\n",
        first_entry as u64,
        last_entry as u64,
        now as u64
    );
}

/// The two kinds of variable a stream carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariableKind {
    Host,
    Chart,
}

/// `VARIABLE`, with 7 decimals as C's `printf()` writes them.
pub fn variable(out: &mut Vec<u8>, kind: VariableKind, name: &[u8], v: f64) {
    out.extend_from_slice(match kind {
        VariableKind::Host => b"VARIABLE HOST ",
        VariableKind::Chart => b"VARIABLE CHART ",
    });
    out.extend_from_slice(name);
    out.extend_from_slice(b" = ");
    if v.is_nan() {
        out.extend_from_slice(if v.is_sign_negative() {
            b"-nan"
        } else {
            b"nan"
        });
        out.push(b'\n');
    } else {
        // infinity prints as "inf" in both languages
        append!(out, "{v:.7}\n");
    }
}

/// `LABEL`.
pub fn host_label(out: &mut Vec<u8>, name: &[u8], source: u32, value: &[u8]) {
    out.extend_from_slice(b"LABEL");
    quoted(out, &[name]);
    append!(out, " = {source}");
    quoted(out, &[value]);
    out.push(b'\n');
}

/// `OVERWRITE`, which commits the labels sent before it.
pub fn overwrite_labels(out: &mut Vec<u8>) {
    out.extend_from_slice(b"OVERWRITE labels\n");
}

/// `BEGIN2`.
#[inline]
pub fn begin2(
    out: &mut Vec<u8>,
    encodings: Encodings,
    slot: Option<u32>,
    id: &[u8],
    update_every: Value<'_>,
    end_time: Value<'_>,
    wall_clock_time: Value<'_>,
) {
    head(out, "BEGIN2", encodings, slot, id, b'\'');
    spaced(out, encodings, update_every);
    spaced(out, encodings, end_time);
    spaced(out, encodings, wall_clock_time);
    out.push(b'\n');
}

/// `buffer_print_sn_flags()`.
#[inline]
fn sn_flags(out: &mut Vec<u8>, flags: SnFlags, send_anomaly_bit: bool) {
    if flags == EMPTY_SLOT {
        out.push(b'E');
        return;
    }
    let start = out.len();
    if send_anomaly_bit && flags.0 & SnFlags::NOT_ANOMALOUS.0 != 0 {
        out.push(b'A');
    }
    if flags.0 & SnFlags::RESET.0 != 0 {
        out.push(b'R');
    }
    if out.len() == start {
        out.extend_from_slice(b"''");
    }
}

/// `SET2`.
#[inline]
pub fn set2(
    out: &mut Vec<u8>,
    encodings: Encodings,
    slot: Option<u32>,
    id: &[u8],
    collected: Value<'_>,
    stored: Value<'_>,
    flags: SnFlags,
) {
    head(out, "SET2", encodings, slot, id, b'\'');
    spaced(out, encodings, collected);
    spaced(out, encodings, stored);
    out.push(b' ');
    sn_flags(out, flags, true);
    out.push(b'\n');
}

/// `END2`.
#[inline]
pub fn end2(out: &mut Vec<u8>) {
    out.extend_from_slice(b"END2\n");
}

/// `BEGIN` of a peer without interpolated data. 0 microseconds lets the receiver measure the time.
pub fn begin(out: &mut Vec<u8>, id: &[u8], microseconds: u64) {
    head(out, "BEGIN", Encodings::metrics(false), None, id, b'"');
    append!(out, " {microseconds}\n");
}

/// The value of a `SET`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SetValue {
    Int(i64),
    /// Only for peers with the float baseline capability.
    Float(f64),
}

/// `SET`.
pub fn set(out: &mut Vec<u8>, id: &[u8], v: SetValue) {
    head(out, "SET", Encodings::metrics(false), None, id, b'"');
    out.extend_from_slice(b" = ");
    match v {
        SetValue::Int(n) => number::push_i64(out, Encoding::Decimal, n),
        SetValue::Float(n) => number::push_f64(out, Encoding::Decimal, n),
    }
    out.push(b'\n');
}

/// `END`.
pub fn end(out: &mut Vec<u8>) {
    out.extend_from_slice(b"END\n");
}

/// The `RBEGIN` that opens a replication reply by naming the chart.
pub fn replay_begin_chart(out: &mut Vec<u8>, encodings: Encodings, slot: Option<u32>, id: &[u8]) {
    head(out, "RBEGIN", encodings, slot, id, b'\'');
    out.push(b'\n');
}

/// The `RBEGIN` of one point in time.
pub fn replay_begin(
    out: &mut Vec<u8>,
    encodings: Encodings,
    slot: Option<u32>,
    start: i64,
    end: i64,
    now: i64,
) {
    head(out, "RBEGIN", encodings, slot, b"", b'\'');
    for time in [start, end, now] {
        spaced(out, encodings, Value::Unsigned(time as u64));
    }
    out.push(b'\n');
}

/// `RSET`. The anomaly bit is written only to peers with interpolated data.
pub fn replay_set(
    out: &mut Vec<u8>,
    encodings: Encodings,
    slot: Option<u32>,
    id: &[u8],
    v: f64,
    flags: SnFlags,
    send_anomaly_bit: bool,
) {
    head(out, "RSET", encodings, slot, id, b'"');
    spaced(out, encodings, Value::Double(v));
    out.push(b' ');
    sn_flags(out, flags, send_anomaly_bit);
    out.push(b'\n');
}

/// `RDSTATE`. Like the other replication lines, it takes [`Encodings::replication`].
#[allow(clippy::too_many_arguments)]
pub fn replay_dimension_state(
    out: &mut Vec<u8>,
    encodings: Encodings,
    slot: Option<u32>,
    id: &[u8],
    last_collected_ut: u64,
    last_collected: SetValue,
    last_calculated: f64,
    last_stored: f64,
) {
    head(out, "RDSTATE", encodings, slot, id, b'\'');
    spaced(out, encodings, Value::Unsigned(last_collected_ut));
    let baseline = match last_collected {
        SetValue::Int(n) => Value::Signed(n),
        SetValue::Float(n) => Value::Double(n),
    };
    spaced(out, encodings, baseline);
    spaced(out, encodings, Value::Double(last_calculated));
    spaced(out, encodings, Value::Double(last_stored));
    out.push(b'\n');
}

/// `RSSTATE`.
pub fn replay_chart_state(
    out: &mut Vec<u8>,
    encodings: Encodings,
    last_collected_ut: u64,
    last_updated_ut: u64,
) {
    out.extend_from_slice(b"RSSTATE");
    spaced(out, encodings, Value::Unsigned(last_collected_ut));
    spaced(out, encodings, Value::Unsigned(last_updated_ut));
    out.push(b'\n');
}

/// The contents of a `REND`.
#[derive(Clone, Copy, Debug)]
pub struct ReplayEndLine {
    pub update_every: i64,
    pub first_entry: i64,
    pub last_entry: i64,
    pub start_streaming: bool,
    pub after: i64,
    pub before: i64,
    pub now: i64,
}

/// `REND`.
pub fn replay_end(out: &mut Vec<u8>, encodings: Encodings, r: &ReplayEndLine) {
    out.extend_from_slice(b"REND");
    spaced(out, encodings, Value::Signed(r.update_every));
    spaced(out, encodings, Value::Unsigned(r.first_entry as u64));
    spaced(out, encodings, Value::Unsigned(r.last_entry as u64));
    out.extend_from_slice(if r.start_streaming {
        b" true  "
    } else {
        b" false "
    });
    value(out, encodings, Value::Unsigned(r.after as u64));
    spaced(out, encodings, Value::Unsigned(r.before as u64));
    spaced(out, encodings, Value::Unsigned(r.now as u64));
    out.push(b'\n');
}

/// `REPLAY_CHART`, the request of a parent.
pub fn replay_chart(out: &mut Vec<u8>, id: &[u8], start_streaming: bool, after: i64, before: i64) {
    out.extend_from_slice(b"REPLAY_CHART");
    quoted(out, &[id, if start_streaming { b"true" } else { b"false" }]);
    append!(out, " {} {}\n", after as u64, before as u64);
}

/// A function as a child announces it.
#[derive(Clone, Copy, Debug)]
pub struct FunctionDefinition<'a> {
    pub name: &'a [u8],
    pub timeout_s: i32,
    pub help: &'a [u8],
    pub tags: &'a [u8],
    pub access: Access,
    pub priority: i32,
    pub version: u32,
}

/// `FUNCTION GLOBAL`.
pub fn function(out: &mut Vec<u8>, f: &FunctionDefinition<'_>) {
    out.extend_from_slice(b"FUNCTION GLOBAL");
    quoted(out, &[f.name]);
    append!(out, " {}", f.timeout_s);
    quoted(out, &[f.help, f.tags]);
    append!(out, " 0x{:x} {} {}\n", f.access.0, f.priority, f.version);
}

/// The one function a child announces for all its dynamic configuration.
pub fn config_function(out: &mut Vec<u8>) {
    out.extend_from_slice(
        b"FUNCTION GLOBAL config 120 \"Dynamic configuration\" \"config\" 0x8 1000\n",
    );
}

/// `FUNCTION_DEL GLOBAL`.
pub fn function_del(out: &mut Vec<u8>, name: &[u8]) {
    out.extend_from_slice(b"FUNCTION_DEL GLOBAL");
    quoted(out, &[name]);
    out.push(b'\n');
}

/// A whole function result: the begin line, the body and the end line.
pub fn function_result(
    out: &mut Vec<u8>,
    transaction: &[u8],
    status: i32,
    content_type: &[u8],
    expires: i64,
    body: &[u8],
) {
    out.extend_from_slice(b"FUNCTION_RESULT_BEGIN");
    quoted(out, &[transaction]);
    append!(out, " {status}");
    quoted(out, &[content_type]);
    append!(out, " {expires}\n");
    out.extend_from_slice(body);
    out.extend_from_slice(b"\nFUNCTION_RESULT_END\n");
}

/// `FUNCTION_PROGRESS` with numbers: a child answering its parent.
pub fn progress(out: &mut Vec<u8>, transaction: &[u8], done: u64, all: u64) {
    out.extend_from_slice(b"FUNCTION_PROGRESS '");
    out.extend_from_slice(transaction);
    append!(out, "' {done} {all}\n");
}

/// `CLAIMED_ID`; an all zero claim id is sent as `NULL`.
pub fn claimed_id(out: &mut Vec<u8>, machine_guid: &[u8], claim_id: &str) {
    out.extend_from_slice(b"CLAIMED_ID '");
    out.extend_from_slice(machine_guid);
    append!(
        out,
        "' '{}'\n",
        if claim_id.is_empty() {
            "NULL"
        } else {
            claim_id
        }
    );
}

/// `NODE_ID`, parent to child.
pub fn node_id(out: &mut Vec<u8>, claim_id: &str, node_id: &str, url: &str) {
    append!(out, "NODE_ID '{claim_id}' '{node_id}' '{url}'\n");
}

/// A `JSON` payload with its delimiters.
pub fn json(out: &mut Vec<u8>, kind: JsonKind, payload: &[u8]) {
    out.extend_from_slice(match kind {
        JsonKind::StreamPath => b"JSON STREAM_PATH\n",
        JsonKind::MlModel => b"JSON ML_MODEL\n",
        JsonKind::Unknown => b"JSON\n",
    });
    out.extend_from_slice(payload);
    out.extend_from_slice(b"\nJSON_PAYLOAD_END\n");
}

/// A function call on its way to a plugin or a child.
#[derive(Clone, Copy, Debug)]
pub struct FunctionCall<'a> {
    pub transaction: &'a [u8],
    pub timeout_s: i32,
    pub function: &'a [u8],
    pub access: Access,
    pub source: &'a [u8],
}

/// `FUNCTION`, or `FUNCTION_PAYLOAD` when `payload` is a content type and a non empty body. The caller must have
/// validated the body: it could otherwise smuggle commands to the receiver.
pub fn call_function(out: &mut Vec<u8>, call: &FunctionCall<'_>, payload: Option<(&str, &[u8])>) {
    let payload = payload.filter(|(_, body)| !body.is_empty());
    out.extend_from_slice(if payload.is_some() {
        b"FUNCTION_PAYLOAD "
    } else {
        b"FUNCTION "
    });
    out.extend_from_slice(call.transaction);
    append!(out, " {}", call.timeout_s);
    quoted(out, &[call.function]);
    append!(out, " \"0x{:x}\"", call.access.0);
    quoted(out, &[call.source]);
    if let Some((content_type, body)) = payload {
        quoted(out, &[content_type.as_bytes()]);
        out.push(b'\n');
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nFUNCTION_PAYLOAD_END");
    }
    out.push(b'\n');
}

/// `FUNCTION_CANCEL`.
pub fn call_cancel(out: &mut Vec<u8>, transaction: &[u8]) {
    out.extend_from_slice(b"FUNCTION_CANCEL ");
    out.extend_from_slice(transaction);
    out.push(b'\n');
}

/// `FUNCTION_PROGRESS` without numbers: somebody is still waiting.
pub fn call_progress(out: &mut Vec<u8>, transaction: &[u8]) {
    out.extend_from_slice(b"FUNCTION_PROGRESS ");
    out.extend_from_slice(transaction);
    out.push(b'\n');
}

/// `QUIT`, asking a plugin to exit.
pub fn quit(out: &mut Vec<u8>) {
    out.extend_from_slice(b"QUIT\n");
}
