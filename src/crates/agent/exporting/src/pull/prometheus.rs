// SPDX-License-Identifier: GPL-3.0-or-later
//! The Prometheus text format.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::Path;

use nd_base::Algorithm;
use nd_text::number::print_f64;

use super::Options;
use crate::config::{DataSource, PullConfig};
use crate::sanitize::{prometheus_label, prometheus_name, prometheus_units, prometheus_value};
use crate::source::{Chart, Collected, Dimension, Host};
use crate::value::{self, Window};

pub(super) struct Text<'a> {
    config: &'a PullConfig,
    host_prefix: &'a Path,
    options: &'a Options<'a>,
    window: Window,
    now_ms: i64,
    out: String,
    /// The contexts that have their `HELP` and `TYPE` lines.
    described: HashSet<String>,
}

/// Appends `name="value"`.
fn label(out: &mut String, prefix: &str, name: &str, value: &str) {
    let _ = write!(out, "{prefix}{name}=\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Appends `,name="value"` for each label that repeats neither another nor `prefix` with one of `reserved`, which would
/// make the text invalid.
fn extra_labels(
    out: &mut String,
    prefix: &str,
    reserved: &[&str],
    labels: impl FnOnce(&mut dyn FnMut(&str, &str)),
) {
    let mut taken: Vec<String> = Vec::new();
    labels(&mut |name, value| {
        let name = prometheus_label(name);
        let value = prometheus_value(value);
        let is_reserved = name
            .strip_prefix(prefix)
            .is_some_and(|own| reserved.contains(&own));
        if !name.is_empty() && !value.is_empty() && !is_reserved && !taken.contains(&name) {
            out.push(',');
            label(out, "", &name, value);
            taken.push(name);
        }
    });
}

fn float(out: &mut String, value: f64) {
    if value.is_nan() {
        out.push_str("NaN");
    } else if value.is_infinite() {
        out.push_str(if value > 0.0 { "+Inf" } else { "-Inf" });
    } else {
        let mut bytes = Vec::new();
        print_f64(&mut bytes, value);
        out.push_str(&String::from_utf8_lossy(&bytes));
    }
}

/// The `netdata_os_info` labels of an `os-release` file: only letters and `_` in keys, no quotes in values.
fn os_labels(file: &str) -> Vec<(String, String)> {
    file.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| {
            let key = key
                .chars()
                .filter(|c| c.is_ascii_alphabetic() || *c == '_')
                .map(|c| c.to_ascii_lowercase())
                .collect();
            let value = value
                .chars()
                .filter(|c| matches!(c, ' '..='~') && !matches!(c, '"' | '\''))
                .collect();
            (key, value)
        })
        .collect()
}

impl<'a> Text<'a> {
    pub(super) fn new(
        config: &'a PullConfig,
        host_prefix: &'a Path,
        options: &'a Options<'a>,
        window: Window,
        now_ms: i64,
    ) -> Self {
        Self {
            config,
            host_prefix,
            options,
            window,
            now_ms,
            out: String::new(),
            described: HashSet::new(),
        }
    }

    pub(super) fn finish(self) -> Vec<u8> {
        self.out.into_bytes()
    }

    fn end_line(&mut self, at: i64) {
        if self.options.timestamps {
            let _ = write!(self.out, " {at}");
        }
        self.out.push('\n');
    }

    fn os_info(&mut self, hostname: &str) {
        let read = |name: &str| std::fs::read_to_string(self.host_prefix.join(name)).ok();
        let root = if self.host_prefix.as_os_str().is_empty() {
            "/etc"
        } else {
            "etc"
        };
        let Some(file) =
            read(&format!("{root}/os-release")).or_else(|| read(&format!("{root}/lsb-release")))
        else {
            return;
        };
        self.out.push_str("netdata_os_info{");
        label(&mut self.out, "", "instance", hostname);
        extra_labels(&mut self.out, "", &["instance"], |visit| {
            for (key, value) in os_labels(&file) {
                visit(&key, &value);
            }
        });
        self.out.push_str("} 1");
        self.end_line(self.now_ms);
    }

    pub(super) fn host<H: Host>(&mut self, host: &H, all_hosts: bool) {
        let info = host.info();
        let hostname = prometheus_value(info.hostname);
        let labels = self.config.labels;

        self.out.push_str("netdata_info{");
        label(&mut self.out, "", "instance", hostname);
        label(&mut self.out, ",", "application", info.program_name);
        label(&mut self.out, ",", "version", info.program_version);
        if labels.any() {
            let reserved = ["instance", "application", "version"];
            extra_labels(&mut self.out, "", &reserved, |visit| {
                host.labels(&mut |l| {
                    if labels.accepts(&l) {
                        visit(l.name, l.value);
                    }
                });
            });
        }
        self.out.push_str("} 1");
        self.end_line(self.now_ms);

        // every other line of the host carries this when several hosts share the answer
        let mut instance = String::new();
        if all_hosts {
            label(
                &mut instance,
                &format!(",{}", self.config.label_prefix),
                "instance",
                hostname,
            );
        }

        if labels.automatic {
            self.os_info(info.hostname);
        }

        if self.options.variables {
            let now = self.window.before * 1000;
            for (name, value) in host.variables() {
                if !value.is_finite() {
                    continue;
                }
                let name = prometheus_name(&name);
                let _ = write!(
                    self.out,
                    "{}_{}",
                    self.options.prefix,
                    prometheus_value(&name)
                );
                if let Some(labels) = instance.strip_prefix(',') {
                    let _ = write!(self.out, "{{{labels}}}");
                }
                let _ = write!(self.out, " {value:.7}");
                self.end_line(now);
            }
        }

        // the metrics of one context stay together
        let mut contexts: Vec<Vec<H::Chart>> = Vec::new();
        let mut index = HashMap::new();
        for chart in host.charts() {
            let context = chart.info().context.to_string();
            let at = *index.entry(context).or_insert_with(|| {
                contexts.push(Vec::new());
                contexts.len() - 1
            });
            if let Some(charts) = contexts.get_mut(at) {
                charts.push(chart);
            }
        }
        for chart in contexts.iter().flatten() {
            self.chart(chart, &instance);
        }
    }

    fn chart<C: Chart>(&mut self, chart: &C, instance: &str) {
        let info = chart.info();
        let options = self.options;
        let matched = if self.config.send_names {
            info.name
        } else {
            info.id
        };
        // a filter of the request takes the place of `send charts matching`
        let charts = options.filter.as_ref().unwrap_or(&self.config.charts);
        if !charts.matches(matched) {
            return;
        }
        let dimensions = chart.dimensions();
        if !value::is_exportable(&info, dimensions.len(), options.source) {
            return;
        }

        let chart_name = if options.names && !info.name.is_empty() {
            info.name
        } else {
            info.id
        };
        let lp = &self.config.label_prefix;
        let prefix = options.prefix;
        let context = prometheus_name(info.context);
        let as_collected = options.source == DataSource::AsCollected;
        let heterogeneous = as_collected && value::is_heterogeneous(&dimensions);
        let from_prometheus = as_collected && info.module == "prometheus";
        let units = if options.source == DataSource::Average && !options.hide_units {
            prometheus_units(info.units, options.old_units)
        } else {
            String::new()
        };

        let mut chart_labels = String::new();
        let reserved = ["chart", "dimension", "family", "instance"];
        extra_labels(&mut chart_labels, lp, &reserved, |visit| {
            chart.labels(&mut |l| {
                if !l.name.starts_with('_') {
                    visit(l.name, l.value);
                }
            });
        });

        for dimension in &dimensions {
            let d = dimension.info();
            let latest = dimension.latest();
            if latest.collected_time == 0 || d.obsolete {
                continue;
            }
            let dimension_name = if options.names && !d.name.is_empty() {
                d.name
            } else {
                d.id
            };
            let mut in_name = None;
            let (suffix, kind, value, at) = if as_collected {
                if ((latest.collected_time / 1_000_000) as i64) < self.window.after {
                    continue;
                }
                let counter = matches!(
                    d.algorithm,
                    Algorithm::Incremental | Algorithm::PercentOfIncrementalRow
                );
                let suffix = if counter && !from_prometheus {
                    "_total"
                } else {
                    ""
                };
                let kind = if counter { "counter" } else { "gauge" };
                if heterogeneous {
                    in_name = Some(prometheus_name(dimension_name));
                }
                let value = if from_prometheus || d.float {
                    let scaled =
                        latest.collected.as_f64() * f64::from(d.multiplier) / f64::from(d.divisor);
                    Collected::Float(scaled)
                } else {
                    latest.collected
                };
                let at = (latest.collected_time / 1000) as i64;
                (suffix, kind, value, at)
            } else {
                let Some((value, at)) = dimension
                    .metric()
                    .and_then(|metric| {
                        value::stored(metric, info.update_every, self.window, options.source)
                    })
                    .filter(|(value, _)| value.is_finite())
                else {
                    continue;
                };
                let suffix = if options.source == DataSource::Sum {
                    "_sum"
                } else {
                    "_average"
                };
                (suffix, "gauge", Collected::Float(value), at * 1000)
            };

            if !self.described.contains(&context) {
                self.described.insert(context.clone());
                let metric = format!("{prefix}_{context}{units}{suffix}");
                let title = info.title.replace('\\', "\\\\").replace('\n', "\\n");
                let _ = writeln!(self.out, "# HELP {metric} {title}");
                let _ = writeln!(self.out, "# TYPE {metric} {kind}");
            }

            let _ = write!(self.out, "{prefix}_{context}{units}");
            if let Some(dimension) = &in_name {
                let _ = write!(self.out, "_{dimension}");
            }
            let _ = write!(self.out, "{suffix}{{");
            label(&mut self.out, lp, "chart", prometheus_value(chart_name));
            if in_name.is_none() {
                let value = prometheus_value(dimension_name);
                self.out.push(',');
                label(&mut self.out, lp, "dimension", value);
            }
            let family = prometheus_value(info.family);
            self.out.push(',');
            label(&mut self.out, lp, "family", family);
            self.out.push_str(&chart_labels);
            self.out.push_str(instance);
            self.out.push_str("} ");
            match value {
                Collected::Integer(v) => {
                    let _ = write!(self.out, "{v}");
                }
                Collected::Float(v) if as_collected => float(&mut self.out, v),
                Collected::Float(v) => {
                    let _ = write!(self.out, "{v:.7}");
                }
            }
            self.end_line(at);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_lines_of_os_release_become_labels() {
        let file = "PRETTY_NAME=\"Debian 13\"\nID=debian\nVERSION_ID='13'\nbroken\nA1-B=x\\y\t\n";
        let labels = super::os_labels(file);
        let labels: Vec<(&str, &str)> = labels
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            labels,
            [
                ("pretty_name", "Debian 13"),
                ("id", "debian"),
                ("version_id", "13"),
                ("ab", "x\\y")
            ]
        );
    }
}
