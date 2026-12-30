// SPDX-License-Identifier: GPL-3.0-or-later
//! The walk over hosts, charts and dimensions that fills the batches of the instances, and the text and JSON formats.
//! Remote write is in its own module.

use std::io::Write;

use nd_storage::Metric;
use nd_text::json::escape_into;
use nd_text::number::print_f64_fixed;

use crate::config::{Connector, DataSource, Instance, Transport};
use crate::remote_write::RemoteWrite;
use crate::source::{
    Chart, ChartInfo, Collected, Dimension, DimensionInfo, Host, HostInfo, Latest, Source,
};
use crate::value::{self, Window};
use crate::{Label, sanitize};

/// What one instance sends for one interval.
#[derive(Clone, Debug, Default)]
pub(crate) struct Batch {
    /// The request body, without protocol headers.
    pub(crate) body: Vec<u8>,
    /// How many values are in it.
    pub(crate) metrics: u64,
}

/// A host as one instance sees it.
pub(crate) struct HostRecord<'a> {
    pub(crate) info: HostInfo<'a>,
    /// The name it is exported under.
    pub(crate) hostname: &'a str,
    /// The labels the instance sends, as `(name, value)`.
    pub(crate) labels: &'a [(String, String)],
    pub(crate) now_ms: i64,
}

pub(crate) struct ChartRecord<'a> {
    pub(crate) info: ChartInfo<'a>,
    pub(crate) heterogeneous: bool,
}

pub(crate) struct DimensionRecord<'a> {
    pub(crate) info: DimensionInfo<'a>,
    pub(crate) latest: Latest,
    pub(crate) metric: Option<&'a dyn Metric>,
}

pub(crate) trait Format {
    fn host(&mut self, instance: &Instance, host: &HostRecord<'_>);
    fn chart(&mut self, instance: &Instance, chart: &ChartRecord<'_>);
    /// True when a value was written.
    fn dimension(
        &mut self,
        instance: &Instance,
        chart: &ChartRecord<'_>,
        dimension: &DimensionRecord<'_>,
        window: Window,
    ) -> bool;
    /// How many variables were written.
    fn variables(
        &mut self,
        _instance: &Instance,
        _variables: &[(String, f64)],
        _now_ms: i64,
    ) -> u64 {
        0
    }
    fn finish(self: Box<Self>) -> Vec<u8>;
}

fn name<'a>(send_names: bool, id: &'a str, name: &'a str) -> &'a str {
    if send_names && !name.is_empty() {
        name
    } else {
        id
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Graphite,
    Json,
    Telnet,
    OpenTsdbHttp,
}

/// The formats made of one record per value.
struct Records {
    kind: Kind,
    /// The records are items of one JSON array.
    array: bool,
    out: Vec<u8>,
    /// What every record of the host shares: Graphite's `prefix.host`, JSON's opening, OpenTSDB's tags.
    host_head: Vec<u8>,
    host_tail: Vec<u8>,
    /// What every record of the chart shares, up to the dimension.
    chart_head: Vec<u8>,
}

fn quoted(out: &mut Vec<u8>, key: &str, value: &str) {
    out.push(b'"');
    escape_into(out, key);
    out.extend_from_slice(b"\":\"");
    escape_into(out, value);
    out.extend_from_slice(b"\",");
}

fn fixed(out: &mut Vec<u8>, value: f64) {
    if value.is_nan() {
        out.extend_from_slice(b"nan");
    } else {
        // writing into a vector cannot fail
        let _ = write!(out, "{value:.7}");
    }
}

impl Records {
    fn new(kind: Kind, array: bool) -> Self {
        Self {
            kind,
            array,
            out: if array { b"[\n".to_vec() } else { Vec::new() },
            host_head: Vec::new(),
            host_tail: Vec::new(),
            chart_head: Vec::new(),
        }
    }

    fn value(&self, value: Collected, out: &mut Vec<u8>) {
        match value {
            Collected::Integer(v) => {
                let _ = write!(out, "{v}");
            }
            Collected::Float(v) if self.kind == Kind::Json => print_f64_fixed(out, v),
            Collected::Float(v) => fixed(out, v),
        }
    }

    fn record(&mut self, instance: &Instance, info: &DimensionInfo<'_>, value: Collected, at: i64) {
        // timestamps are unsigned on the wire
        let at = at as u64;
        let mut out = std::mem::take(&mut self.out);
        if self.array && out.len() > 2 {
            out.extend_from_slice(b",\n");
        }
        out.extend_from_slice(&self.chart_head);
        let dimension = name(instance.send_names, info.id, info.name);
        match self.kind {
            Kind::Graphite => {
                out.extend_from_slice(sanitize::dotted_name(dimension).as_bytes());
                out.extend_from_slice(&self.host_tail);
                out.push(b' ');
                self.value(value, &mut out);
                let _ = writeln!(out, " {at}");
            }
            Kind::Telnet => {
                out.extend_from_slice(sanitize::dotted_name(dimension).as_bytes());
                let _ = write!(out, " {at} ");
                self.value(value, &mut out);
                out.extend_from_slice(&self.host_tail);
                out.push(b'\n');
            }
            Kind::OpenTsdbHttp => {
                escape_into(&mut out, sanitize::dotted_name(dimension));
                let _ = write!(out, "\",\"timestamp\":{at},\"value\":");
                self.value(value, &mut out);
                out.extend_from_slice(&self.host_tail);
            }
            Kind::Json => {
                escape_into(&mut out, info.id);
                out.extend_from_slice(b"\",\"name\":\"");
                escape_into(&mut out, info.name);
                out.extend_from_slice(b"\",\"value\":");
                self.value(value, &mut out);
                let _ = write!(out, ",\"timestamp\":{at}}}");
                if !self.array {
                    out.push(b'\n');
                }
            }
        }
        self.out = out;
    }
}

impl Format for Records {
    fn host(&mut self, instance: &Instance, host: &HostRecord<'_>) {
        self.host_head.clear();
        self.host_tail.clear();
        let head = &mut self.host_head;
        let tail = &mut self.host_tail;
        match self.kind {
            Kind::Graphite => {
                head.extend_from_slice(sanitize::graphite_path(&instance.prefix).as_bytes());
                head.push(b'.');
                head.extend_from_slice(sanitize::graphite_path(host.hostname).as_bytes());
                for (name, value) in host.labels {
                    let _ = write!(tail, ";{name}={}", sanitize::graphite_value(value));
                }
            }
            Kind::Telnet => {
                let _ = write!(tail, " host={}", sanitize::opentsdb_metadata(host.hostname));
                if instance.labels.any() {
                    tail.push(b' ');
                    for (i, (name, value)) in host.labels.iter().enumerate() {
                        let space = if i == 0 { "" } else { " " };
                        let _ = write!(tail, "{space}{name}={}", sanitize::opentsdb_value(value));
                    }
                }
            }
            Kind::OpenTsdbHttp => {
                tail.extend_from_slice(b",\"tags\":{");
                quoted(tail, "host", host.hostname);
                for (name, value) in host.labels {
                    quoted(tail, name, &sanitize::opentsdb_value(value));
                }
                tail.pop();
                tail.extend_from_slice(b"}}");
            }
            Kind::Json => {
                head.push(b'{');
                quoted(head, "prefix", &instance.prefix);
                quoted(head, "hostname", host.hostname);
                if instance.labels.any() {
                    head.extend_from_slice(b"\"labels\":{");
                    for (i, (name, value)) in host.labels.iter().enumerate() {
                        if i > 0 {
                            head.push(b',');
                        }
                        head.push(b'"');
                        escape_into(head, name);
                        let _ = write!(head, "\":\"{}\"", sanitize::json_value(value));
                    }
                    head.extend_from_slice(b"},");
                }
            }
        }
    }

    fn chart(&mut self, instance: &Instance, chart: &ChartRecord<'_>) {
        let info = &chart.info;
        let chart_name = name(instance.send_names, info.id, info.name);
        self.chart_head.clear();
        let head = &mut self.chart_head;
        match self.kind {
            Kind::Graphite => {
                head.extend_from_slice(&self.host_head);
                let _ = write!(head, ".{}.", sanitize::dotted_name(chart_name));
            }
            Kind::Telnet => {
                let prefix = sanitize::opentsdb_metadata(&instance.prefix);
                let _ = write!(head, "put {prefix}.{}.", sanitize::dotted_name(chart_name));
            }
            Kind::OpenTsdbHttp => {
                head.extend_from_slice(b"{\"metric\":\"");
                escape_into(head, &instance.prefix);
                head.push(b'.');
                escape_into(head, sanitize::dotted_name(chart_name));
                head.push(b'.');
            }
            Kind::Json => {
                head.extend_from_slice(&self.host_head);
                quoted(head, "chart_id", info.id);
                quoted(head, "chart_name", info.name);
                quoted(head, "chart_family", info.family);
                quoted(head, "chart_context", info.context);
                quoted(head, "chart_type", info.type_id);
                quoted(head, "units", info.units);
                head.extend_from_slice(b"\"id\":\"");
            }
        }
    }

    fn dimension(
        &mut self,
        instance: &Instance,
        chart: &ChartRecord<'_>,
        dimension: &DimensionRecord<'_>,
        window: Window,
    ) -> bool {
        let (value, at) = if instance.source == DataSource::AsCollected {
            let time = dimension.latest.collected_time;
            if time == 0 {
                return false;
            }
            (dimension.latest.collected, (time / 1_000_000) as i64)
        } else {
            let Some((value, at)) = dimension.metric.and_then(|metric| {
                value::stored(metric, chart.info.update_every, window, instance.source)
            }) else {
                return false;
            };
            (Collected::Float(value), at)
        };
        // OpenTSDB has no way to take a value that is not a number
        if matches!(self.kind, Kind::Telnet | Kind::OpenTsdbHttp)
            && matches!(value, Collected::Float(v) if !v.is_finite())
        {
            return false;
        }
        self.record(instance, &dimension.info, value, at);
        true
    }

    fn finish(mut self: Box<Self>) -> Vec<u8> {
        if self.array {
            self.out.extend_from_slice(b"\n]\n");
        }
        self.out
    }
}

fn formatter(instance: &Instance) -> Box<dyn Format> {
    match &instance.connector {
        Connector::Graphite(_) => Box::new(Records::new(Kind::Graphite, false)),
        Connector::Json(t) => Box::new(Records::new(Kind::Json, *t != Transport::Plain)),
        Connector::OpenTsdb(Transport::Plain) => Box::new(Records::new(Kind::Telnet, false)),
        Connector::OpenTsdb(_) => Box::new(Records::new(Kind::OpenTsdbHttp, true)),
        // one JSON object per line, each of which becomes a document
        Connector::MongoDb { .. } => Box::new(Records::new(Kind::Json, false)),
        Connector::RemoteWrite { .. } => Box::new(RemoteWrite::default()),
    }
}

struct Job<'a> {
    instance: &'a Instance,
    window: Window,
    format: Box<dyn Format>,
    metrics: u64,
}

fn labels_for(
    instance: &Instance,
    walk: impl FnOnce(&mut dyn FnMut(Label<'_>)),
) -> Vec<(String, String)> {
    let mut labels = Vec::new();
    if instance.labels.any() {
        walk(&mut |label| {
            if instance.labels.accepts(&label) {
                labels.push((label.name.to_string(), label.value.to_string()));
            }
        });
    }
    labels
}

/// One walk for all the instances that are due. The batches come back in the order of `jobs`.
pub(crate) fn format_all<S: Source>(
    source: &S,
    jobs: &[(&Instance, Window)],
    now_ms: i64,
) -> Vec<Batch> {
    let mut jobs: Vec<Job<'_>> = jobs
        .iter()
        .map(|&(instance, window)| Job {
            instance,
            window,
            format: formatter(instance),
            metrics: 0,
        })
        .collect();

    for host in source.hosts() {
        let info = host.info();
        let matched = if info.is_localhost {
            "localhost"
        } else {
            info.hostname
        };
        let mut wanted: Vec<&mut Job<'_>> = jobs
            .iter_mut()
            .filter(|job| job.instance.hosts.matches(matched))
            .collect();
        if wanted.is_empty() {
            continue;
        }
        for job in &mut wanted {
            let labels = labels_for(job.instance, |visit| host.labels(visit));
            let record = HostRecord {
                info,
                hostname: if info.is_localhost {
                    &job.instance.hostname
                } else {
                    info.hostname
                },
                labels: &labels,
                now_ms,
            };
            job.format.host(job.instance, &record);
        }

        for chart in host.charts() {
            let info = chart.info();
            if !wanted
                .iter()
                .any(|job| value::chart_matches(&job.instance.charts, &info))
            {
                continue;
            }
            let dimensions = chart.dimensions();
            let record = ChartRecord {
                info,
                heterogeneous: value::is_heterogeneous(&dimensions),
            };
            let mut charted: Vec<&mut &mut Job<'_>> = wanted
                .iter_mut()
                .filter(|job| {
                    value::chart_matches(&job.instance.charts, &info)
                        && value::is_exportable(&info, dimensions.len(), job.instance.source)
                })
                .collect();
            for job in &mut charted {
                job.format.chart(job.instance, &record);
            }
            for dimension in &dimensions {
                let dimension = DimensionRecord {
                    info: dimension.info(),
                    latest: dimension.latest(),
                    metric: dimension.metric(),
                };
                for job in &mut charted {
                    if job
                        .format
                        .dimension(job.instance, &record, &dimension, job.window)
                    {
                        job.metrics += 1;
                    }
                }
            }
        }

        if wanted.iter().any(|job| job.instance.send_variables) {
            let variables = host.variables();
            for job in &mut wanted {
                if job.instance.send_variables {
                    job.metrics += job.format.variables(job.instance, &variables, now_ms);
                }
            }
        }
    }

    jobs.into_iter()
        .map(|job| Batch {
            body: job.format.finish(),
            metrics: job.metrics,
        })
        .collect()
}

#[cfg(test)]
/// The batch of one instance over a window. `now_ms` stamps what has no time of its own.
pub(crate) fn format_batch<S: Source>(
    instance: &Instance,
    source: &S,
    window: Window,
    now_ms: i64,
) -> Batch {
    format_all(source, &[(instance, window)], now_ms)
        .pop()
        .unwrap_or_default()
}
