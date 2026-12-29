// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v1/allmetrics`: the Prometheus text format and the shell and JSON formats.

mod plain;
mod prometheus;

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use nd_base::Seconds;
use nd_text::pattern::{PrefixMode, Separators, SimplePattern};

use crate::config::{DataSource, PullConfig};
use crate::source::{Host, Source};
use crate::value::Window;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    Text,
    Json,
    Prometheus,
}

impl ContentType {
    /// The `Content-Type` header as the C daemon sends it.
    pub fn header(self) -> &'static str {
        match self {
            Self::Text => "text/plain; charset=utf-8",
            Self::Json => "application/json; charset=utf-8",
            Self::Prometheus => "text/plain; charset=utf-8; version=0.0.4",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub content_type: ContentType,
    pub body: Vec<u8>,
}

/// A request as the web server received it.
#[derive(Clone, Copy, Debug)]
pub struct PullRequest<'a> {
    /// The decoded query parameters, in order.
    pub params: &'a [(&'a str, &'a str)],
    /// Who asks, when there is no `server` parameter.
    pub client_ip: &'a str,
    pub now_us: u64,
}

/// How much is remembered of who scraped when.
const SCRAPERS_MAX: usize = 4096;

/// The pull side. It remembers when each server last scraped, because averages cover the time since then.
pub struct AllMetrics {
    config: PullConfig,
    /// Where `etc/os-release` is read from.
    host_prefix: PathBuf,
    scrapers: Mutex<HashMap<u64, Seconds>>,
    /// The key of a server and a host. The names come from anybody and may be long, so they are not kept.
    keys: RandomState,
}

/// The options of one Prometheus request.
pub(crate) struct Options<'a> {
    pub source: DataSource,
    pub prefix: &'a str,
    pub names: bool,
    pub timestamps: bool,
    pub variables: bool,
    pub old_units: bool,
    pub hide_units: bool,
    pub filter: Option<SimplePattern>,
}

impl AllMetrics {
    pub fn new(config: PullConfig, host_prefix: impl Into<PathBuf>) -> Self {
        Self {
            config,
            host_prefix: host_prefix.into(),
            scrapers: Mutex::new(HashMap::new()),
            keys: RandomState::new(),
        }
    }

    /// The time since `server` last asked about `host`, or one update interval the first time.
    fn window(&self, server: &str, host: &str, now: Seconds) -> Window {
        let server = if server.is_empty() { "default" } else { server };
        let key = self.keys.hash_one((server, host));
        let mut scrapers = self.scrapers.lock().unwrap_or_else(PoisonError::into_inner);
        if scrapers.len() >= SCRAPERS_MAX && !scrapers.contains_key(&key) {
            let oldest = scrapers
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                scrapers.remove(&oldest);
            }
        }
        let start = now - Seconds::from(self.config.update_every);
        let after = scrapers.insert(key, now).filter(|last| *last <= now);
        Window {
            after: after.unwrap_or(start),
            before: now,
        }
    }

    /// Answers a request made on `host`.
    pub fn answer<S: Source>(
        &self,
        source: &S,
        host: &S::Host,
        request: PullRequest<'_>,
    ) -> Response {
        let mut format = "shell";
        let mut server = request.client_ip;
        let mut filter = None;
        let mut options = Options {
            source: self.config.source,
            prefix: &self.config.prefix,
            names: self.config.send_names,
            timestamps: true,
            variables: false,
            old_units: false,
            hide_units: false,
            filter: None,
        };
        for &(name, value) in request.params {
            if value.is_empty() {
                continue;
            }
            let yes = matches!(value, "yes" | "1" | "true");
            match name {
                "format" => format = value,
                "filter" => filter = Some(value),
                "server" => server = value,
                "prefix" => options.prefix = value,
                "data" | "source" | "data source" | "data-source" | "data_source"
                | "datasource" => match DataSource::from_name(value) {
                    Some(source) => options.source = source,
                    None => tracing::error!("EXPORTING: invalid data source method '{value}'."),
                },
                "names" => options.names = yes,
                "timestamps" => options.timestamps = yes,
                "variables" => options.variables = yes,
                "oldunits" => options.old_units = yes,
                "hideunits" => options.hide_units = yes,
                _ => {}
            }
        }
        options.filter = filter
            .map(|list| SimplePattern::new(list, Separators::Whitespace, PrefixMode::Exact, true))
            .filter(|pattern| !pattern.is_empty());

        let ok = |content_type, body| Response {
            status: 200,
            content_type,
            body,
        };
        match format {
            "shell" => ok(
                ContentType::Text,
                plain::shell(host, options.filter.as_ref()),
            ),
            "json" => ok(
                ContentType::Json,
                plain::json(host, options.filter.as_ref()),
            ),
            "prometheus" | "prometheus_all_hosts" => {
                let now = (request.now_us / 1_000_000) as Seconds;
                let window = self.window(server, host.info().machine_guid, now);
                let mut text = prometheus::Text::new(
                    &self.config,
                    &self.host_prefix,
                    &options,
                    window,
                    (request.now_us / 1000) as i64,
                );
                if format == "prometheus" {
                    text.host(host, false);
                } else {
                    for host in source.hosts() {
                        text.host(&host, true);
                    }
                }
                ok(ContentType::Prometheus, text.finish())
            }
            _ => Response {
                status: 400,
                content_type: ContentType::Text,
                body: b"Which format? 'shell', 'prometheus', 'prometheus_all_hosts' and 'json' are currently supported.".to_vec(),
            },
        }
    }
}
