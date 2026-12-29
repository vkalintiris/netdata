// SPDX-License-Identifier: GPL-3.0-or-later
//! The shell and JSON formats: the last stored values of one host.

use std::fmt::Write;

use nd_text::json::escape_into;
use nd_text::number::print_f64_fixed;
use nd_text::pattern::SimplePattern;

use crate::source::{Chart, ChartInfo, Dimension, Host};

/// Longest part of a shell variable name.
const NAME_MAX: usize = 100;

fn is_viewable(info: &ChartInfo<'_>, dimensions: usize) -> bool {
    !info.hidden && !info.obsolete && dimensions > 0 && !info.memory_none
}

fn variable(text: &str) -> String {
    text.bytes()
        .take(NAME_MAX)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                char::from(c.to_ascii_uppercase())
            } else {
                '_'
            }
        })
        .collect()
}

/// Scripts run the answer: a line break would begin a line that is not a comment any more.
fn comment(text: &str) -> String {
    text.replace(|c: char| c.is_control(), " ")
}

pub(super) fn shell<H: Host>(host: &H, filter: Option<&SimplePattern>) -> Vec<u8> {
    let mut out = String::new();
    for chart in host.charts() {
        let info = chart.info();
        let dimensions = chart.dimensions();
        if filter.is_some_and(|f| !f.matches(info.name)) || !is_viewable(&info, dimensions.len()) {
            continue;
        }
        let chart_name = variable(if info.name.is_empty() {
            info.id
        } else {
            info.name
        });
        let units = comment(info.units);
        let _ = write!(
            out,
            "\n# chart: {} (name: {})\n",
            comment(info.id),
            comment(info.name)
        );
        let mut total = 0.0;
        for dimension in &dimensions {
            let d = dimension.info();
            let latest = dimension.latest();
            if latest.collected_time == 0 || d.obsolete {
                continue;
            }
            let name = variable(if d.name.is_empty() { d.id } else { d.name });
            let mut value = latest.stored;
            if !value.is_finite() {
                let _ = writeln!(out, "NETDATA_{chart_name}_{name}=\"\"      # {units}");
                continue;
            }
            if d.multiplier < 0 || d.divisor < 0 {
                value = -value;
            }
            value = value.round();
            if !d.hidden {
                total += value;
            }
            let _ = writeln!(
                out,
                "NETDATA_{chart_name}_{name}=\"{value:.0}\"      # {units}"
            );
        }
        total = total.round();
        let _ = writeln!(
            out,
            "NETDATA_{chart_name}_VISIBLETOTAL=\"{total:.0}\"      # {units}"
        );
    }

    out.push_str("\n# NETDATA ALARMS RUNNING\n");
    for alert in host.alerts() {
        let chart = variable(&alert.chart);
        let name = variable(&alert.name);
        let _ = write!(out, "NETDATA_ALARM_{chart}_{name}_VALUE=\"");
        if alert.value.is_finite() {
            let _ = write!(out, "{:.0}", alert.value.round());
        }
        let _ = writeln!(out, "\"      # {}", comment(&alert.units));
        let _ = writeln!(
            out,
            "NETDATA_ALARM_{chart}_{name}_STATUS=\"{}\"",
            variable(&alert.status)
        );
    }
    out.into_bytes()
}

fn member(out: &mut Vec<u8>, indent: &str, name: &str, value: &str) {
    out.extend_from_slice(indent.as_bytes());
    out.push(b'"');
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b"\":\"");
    escape_into(out, value);
    out.extend_from_slice(b"\",\n");
}

/// Opens `"key": {`, after a comma unless it is the first member.
fn open(out: &mut Vec<u8>, first: bool, indent: &str, key: &str) {
    if !first {
        out.push(b',');
    }
    out.extend_from_slice(indent.as_bytes());
    out.push(b'"');
    escape_into(out, key);
    out.extend_from_slice(b"\": {\n");
}

pub(super) fn json<H: Host>(host: &H, filter: Option<&SimplePattern>) -> Vec<u8> {
    let mut out = b"{".to_vec();
    let mut first_chart = true;
    for chart in host.charts() {
        let info = chart.info();
        let dimensions = chart.dimensions();
        if filter.is_some_and(|f| !f.matches(info.id) && !f.matches(info.name))
            || !is_viewable(&info, dimensions.len())
        {
            continue;
        }
        let last_updated = dimensions
            .iter()
            .filter_map(|d| d.metric().and_then(|m| m.retention()))
            .map(|r| r.last)
            .max()
            .unwrap_or(0);
        open(&mut out, first_chart, "\n\t", info.id);
        first_chart = false;
        member(&mut out, "\t\t", "name", info.name);
        member(&mut out, "\t\t", "family", info.family);
        member(&mut out, "\t\t", "context", info.context);
        member(&mut out, "\t\t", "units", info.units);
        let head = format!("\t\t\"last_updated\": {last_updated},\n\t\t\"dimensions\": {{");
        out.extend_from_slice(head.as_bytes());
        let mut first = true;
        for dimension in &dimensions {
            let d = dimension.info();
            let latest = dimension.latest();
            if latest.collected_time == 0 || d.obsolete {
                continue;
            }
            open(&mut out, first, "\n\t\t\t", d.id);
            first = false;
            member(&mut out, "\t\t\t\t", "name", d.name);
            out.extend_from_slice(b"\t\t\t\t\"value\": ");
            print_f64_fixed(&mut out, latest.stored);
            out.extend_from_slice(b"\n\t\t\t}");
        }
        out.extend_from_slice(b"\n\t\t}\n\t}");
    }
    out.extend_from_slice(b"\n}");
    out
}
