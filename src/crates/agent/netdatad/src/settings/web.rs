// SPDX-License-Identifier: GPL-3.0-or-later
//! `[web]`: the web server and what answers it.

use std::time::Duration;

use nd_config::Config;
use nd_config::sections::web;
use nd_config::sections::web::{Access, GzipStrategy, Mode};
use nd_http::{AccessLists, AccessPattern, Gzip, HeaderSettings, TlsConfig};
use nd_query::Smoothing;

use super::Settings;
use crate::built;

const SECTION: &str = "web";

/// This one never had an effect: the web server asks for no certificates, and streaming has an option of its own.
fn warn_of_unverified(config: &Config) {
    if config.get_bool("web", "ssl skip certificate verification", false) {
        tracing::warn!(
            "[web] 'ssl skip certificate verification' changes nothing. For streaming to a parent with a self-signed \
             certificate, set it in [stream] of stream.conf."
        );
    }
}

/// The limits of the web server on sockets come from the limit of open files, raised by then.
fn quarter_of_open_files() -> i64 {
    nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE)
        .ok()
        .and_then(|(soft, _)| i64::try_from(soft / 4).ok())
        .unwrap_or(256)
}

/// The port as children find it in their environment. It was read before, as a number, when there is a web server.
pub fn default_port_text(config: &Config) -> String {
    config.get(SECTION, "default port", "19999")
}

/// `accept a streaming request every`, in seconds.
pub fn accept_streaming_every(config: &Config) -> i64 {
    config.get_duration_seconds(SECTION, "accept a streaming request every", 0)
}

/// The windows of single and double exponential smoothing. C names both after the second.
pub fn smoothing(config: &Config) -> Smoothing {
    const USUAL: i64 = 15;
    let window = |name| {
        let mut value = config.get_number(SECTION, name, USUAL);
        if value <= 1 {
            value = USUAL;
            config.set_number(SECTION, name, value);
        }
        value
    };
    Smoothing {
        ses_max_window: window("ses max tg_des_window"),
        des_max_window: window("des max tg_des_window"),
    }
}

impl Settings {
    pub fn custom_dashboard_info(&self) -> String {
        self.config.get("web", "custom dashboard_info.js", "")
    }

    pub fn has_web_server(&self) -> bool {
        web::mode(&self.config) != Mode::None
    }

    /// The threads of the web server.
    pub fn web_limits(&self) -> nd_http::Limits {
        nd_http::Limits {
            threads: web::query_threads(&self.config, self.profile, self.threads.cpus),
            stack_size: usize::try_from(self.threads.stack_size).unwrap_or(1 << 20),
            ..nd_http::Limits::default()
        }
    }

    /// `[web]`, for the server.
    pub fn web_server(&self) -> nd_http::Config {
        let config = &self.config;
        let security = web::security(config, &self.directories.config);
        let listen = web::listen(config);
        warn_of_unverified(config);
        let web = web::load(config);
        let list = |access: &Access| {
            AccessPattern::new(&access.from, if access.by_dns { "yes" } else { "no" })
        };
        let seconds = |s: i64| Duration::from_secs(s.max(0).unsigned_abs());
        let max_sockets =
            config.get_number("web", "web server max sockets", quarter_of_open_files());
        nd_http::Config {
            bind_to: listen.bind_to,
            default_port: listen.default_port,
            backlog: listen.backlog,
            user: None,
            max_sockets: usize::try_from(max_sockets).unwrap_or(0),
            idle_timeout: seconds(web.idle_timeout_seconds),
            first_request_timeout: seconds(web.first_request_timeout_seconds),
            access: AccessLists {
                connections: list(&web.connections),
                dashboard: list(&web.dashboard),
                registry: list(&web.registry),
                badges: list(&web.badges),
                management: list(&web.management),
                streaming: list(&web.streaming),
                mcp: list(&web.mcp),
                netdata_conf: list(&web.netdata_conf),
            },
            headers: HeaderSettings {
                server_version: built::VERSION.to_owned(),
                x_frame_options: web.x_frame_options,
                respect_do_not_track: web.respect_do_not_track,
            },
            gzip: web.gzip.then(|| Gzip {
                level: i32::try_from(web.gzip_level).unwrap_or(3),
                strategy: match web.gzip_strategy {
                    GzipStrategy::Default => nd_http::GzipStrategy::Default,
                    GzipStrategy::Filtered => nd_http::GzipStrategy::Filtered,
                    GzipStrategy::HuffmanOnly => nd_http::GzipStrategy::HuffmanOnly,
                    GzipStrategy::Rle => nd_http::GzipStrategy::Rle,
                    GzipStrategy::Fixed => nd_http::GzipStrategy::Fixed,
                },
            }),
            tls: Some(TlsConfig {
                key: security.ssl_key,
                certificate: security.ssl_certificate,
                version: security.tls_version,
                ciphers: security.tls_ciphers,
            }),
        }
    }

    pub fn bearer_protection(&self) -> bool {
        self.config
            .get_bool("web", "bearer token protection", false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_smoothing_window_that_smooths_nothing_is_replaced() {
        let config = Config::new();
        config.set("web", "ses max tg_des_window", "1");
        config.set("web", "des max tg_des_window", "40");
        let read = smoothing(&config);
        assert_eq!((read.ses_max_window, read.des_max_window), (15, 40));
        assert_eq!(config.get("web", "ses max tg_des_window", "?"), "15");
    }
}
