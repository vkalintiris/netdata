// SPDX-License-Identifier: GPL-3.0-or-later
//! Writing the message. Number and string formats follow `libnetdata/buffer/buffer.h`,
//! because a parent stores what it parses.

use std::fmt::Write;

use crate::model::Model;

/// Which dimension a model belongs to.
#[derive(Debug, Clone, Copy)]
pub struct MessageIds<'a> {
    pub machine_guid: &'a str,
    pub chart: &'a str,
    pub dimension: &'a str,
}

/// The JSON of the message, on one line.
pub fn encode_payload(ids: MessageIds<'_>, model: &Model) -> String {
    let mut out = String::with_capacity(512);
    out.push_str("{\"version\":\"1\",\"machine-guid\":");
    push_string(&mut out, ids.machine_guid);
    out.push_str(",\"chart\":");
    push_string(&mut out, ids.chart);
    out.push_str(",\"dimension\":");
    push_string(&mut out, ids.dimension);
    let _ = write!(
        out,
        ",\"model\":{{\"after\":{},\"before\":{},\"min_dist\":",
        model.after, model.before
    );
    push_number(&mut out, model.min_dist);
    out.push_str(",\"max_dist\":");
    push_number(&mut out, model.max_dist);
    out.push_str(",\"cluster_centers\":[");
    for (c, center) in model.centers.iter().enumerate() {
        out.push_str(if c == 0 { "[" } else { ",[" });
        for (i, &value) in center.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_number(&mut out, value);
        }
        out.push(']');
    }
    out.push_str("]}}");
    out
}

/// The whole message as it goes on the stream.
pub fn encode_message(ids: MessageIds<'_>, model: &Model) -> String {
    format!(
        "JSON ML_MODEL\n{}\nJSON_PAYLOAD_END\n",
        encode_payload(ids, model)
    )
}

fn push_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Values that are not finite travel as strings.
fn push_number(out: &mut String, value: f64) {
    if value.is_nan() {
        out.push_str("\"nan\"");
    } else if value.is_infinite() {
        out.push_str(if value > 0.0 { "\"+inf\"" } else { "\"-inf\"" });
    } else {
        push_netdata_double(out, value);
    }
}

/// `print_netdata_double()`: 7 fraction digits, or 18 in the exponent form used from
/// `u64::MAX / 10` up.
fn push_netdata_double(out: &mut String, mut value: f64) {
    if value < 0.0 {
        out.push('-');
        value = value.abs();
    }

    let mut precision: u64 = 10_000_000;
    let mut digits = 7;
    let mut exponent = 0;
    if value >= (u64::MAX / 10) as f64 {
        exponent = value.log10().floor() as i32;
        value /= 10f64.powf(f64::from(exponent));
        precision = 1_000_000_000_000_000_000;
        digits = 18;
    }

    let mut integral = value.trunc() as u64;
    let mut fraction = (value.fract() * precision as f64).round_ties_even() as u64;
    if fraction >= precision {
        integral += 1;
        fraction -= precision;
    }

    let _ = write!(out, "{integral}");
    if fraction != 0 {
        let _ = write!(out, ".{fraction:0digits$}");
        out.truncate(out.trim_end_matches('0').len());
    }
    if exponent != 0 {
        let _ = write!(out, "e+{exponent}");
    }
}
