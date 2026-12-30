// SPDX-License-Identifier: GPL-3.0-or-later
//! `[web]`: the web server and what answers it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nd_config::Config;
use nd_http::{AccessLists, AccessPattern, Gzip, HeaderSettings, TlsConfig};
use nd_query::Smoothing;
use nd_text::SimplePattern;
use nd_text::pattern::{PrefixMode, Separators};

use super::global::Profile;
use super::{Settings, registry};
use crate::built;

const SECTION: &str = "web";

const PORT_DEFAULT: u16 = 19999;
const BACKLOG_DEFAULT: i64 = 4096;

const NETDATA_CONF_FROM: &str = "localhost fd* 10.* 192.168.* 172.16.* 172.17.* 172.18.* 172.19.* 172.20.* \
     172.21.* 172.22.* 172.23.* 172.24.* 172.25.* 172.26.* 172.27.* 172.28.* 172.29.* 172.30.* 172.31.* UNKNOWN";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Security {
    pub ssl_key: PathBuf,
    pub ssl_certificate: PathBuf,
    pub tls_version: String,
    pub tls_ciphers: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No web server.
    None,
    Static,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listen {
    pub backlog: i32,
    pub default_port: u16,
    pub bind_to: String,
}

/// One `allow … from` list and whether client names are looked up for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub from: String,
    pub by_dns: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GzipStrategy {
    Default,
    Filtered,
    HuffmanOnly,
    Rle,
    Fixed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Web {
    pub idle_timeout_seconds: i64,
    pub first_request_timeout_seconds: i64,
    pub respect_do_not_track: bool,
    pub x_frame_options: Option<String>,
    pub connections: Access,
    pub dashboard: Access,
    pub mcp: Access,
    pub badges: Access,
    pub registry: Access,
    pub streaming: Access,
    pub netdata_conf: Access,
    pub management: Access,
    pub gzip: bool,
    pub gzip_strategy: GzipStrategy,
    pub gzip_level: u32,
}

pub fn security(config: &Config, config_dir: &Path) -> Security {
    let ssl = config_dir.join("ssl");
    Security {
        ssl_key: config.get_filename(SECTION, "ssl key", &ssl.join("key.pem")),
        ssl_certificate: config.get_filename(SECTION, "ssl certificate", &ssl.join("cert.pem")),
        tls_version: config.get(SECTION, "tls version", "1.3"),
        tls_ciphers: config.get(SECTION, "tls ciphers", "none"),
    }
}

pub fn mode(config: &Config) -> Mode {
    match config.get(SECTION, "mode", "static-threaded").as_str() {
        "none" => Mode::None,
        _ => Mode::Static,
    }
}

pub fn listen(config: &Config) -> Listen {
    let backlog = config.get_number(SECTION, "listen backlog", BACKLOG_DEFAULT);
    let wanted = config.get_number(SECTION, "default port", PORT_DEFAULT.into());
    let default_port = match u16::try_from(wanted) {
        Ok(port) if port != 0 => port,
        _ => {
            tracing::error!(
                "LISTENER: Invalid listen port {wanted} given. Defaulting to {PORT_DEFAULT}."
            );
            config.set_number(SECTION, "default port", PORT_DEFAULT.into());
            PORT_DEFAULT
        }
    };
    Listen {
        backlog: i32::try_from(backlog).unwrap_or(BACKLOG_DEFAULT as i32),
        default_port,
        bind_to: config.get(SECTION, "bind to", "*"),
    }
}

/// `keys` are the names of the list and of its `by dns` option.
pub(super) fn access(
    config: &Config,
    section: &str,
    keys: (&str, &str),
    default: &str,
    dns_default: &str,
) -> Access {
    let from = config.get(section, keys.0, default);
    let by_dns = match config.get(section, keys.1, dns_default).as_str() {
        "yes" => true,
        "no" => false,
        other => {
            if other != "heuristic" {
                tracing::error!(
                    "Invalid configuration option '{other}' for '{section}'/'{}'. Valid options are 'yes', 'no' \
                     and 'heuristic'. Proceeding with 'heuristic'",
                    keys.1
                );
            }
            SimplePattern::new(&from, Separators::Whitespace, PrefixMode::Exact, true)
                .is_potential_name()
        }
    };
    Access { from, by_dns }
}

pub fn load(config: &Config) -> Web {
    let seconds = |name: &str, default: i64| config.get_duration_seconds(SECTION, name, default);
    let idle = seconds("disconnect idle clients after", 60);
    let first = seconds("timeout for first request", 60);
    // read here for its place in /netdata.conf; streaming takes the value itself
    accept_streaming_every(config);
    let respect_do_not_track = config.get_bool(SECTION, "respect do not track policy", false);
    let frame = config.get(SECTION, "x-frame-options response header", "");

    let web = |what: &str, default: &str, dns_default: &str| {
        let keys = (format!("allow {what} from"), format!("allow {what} by dns"));
        access(config, SECTION, (&keys.0, &keys.1), default, dns_default)
    };
    let connections = web("connections", "localhost *", "heuristic");
    let dashboard = web("dashboard", "localhost *", "heuristic");
    // the mcp list defaults to the dashboard list as configured
    let mcp = web("mcp", &dashboard.from, "heuristic");
    let badges = web("badges", "*", "heuristic");
    let registry = registry::access_list(config);
    let streaming = web("streaming", "*", "heuristic");
    // the wildcards could match names, but the intent is addresses
    let netdata_conf = web("netdata.conf", NETDATA_CONF_FROM, "no");
    let management = web("management", "localhost", "heuristic");

    let gzip = config.get_bool(SECTION, "enable gzip compression", true);
    let gzip_strategy = match config
        .get(SECTION, "gzip compression strategy", "default")
        .as_str()
    {
        "default" => GzipStrategy::Default,
        "filtered" => GzipStrategy::Filtered,
        "huffman only" => GzipStrategy::HuffmanOnly,
        "rle" => GzipStrategy::Rle,
        "fixed" => GzipStrategy::Fixed,
        other => {
            tracing::error!("Invalid compression strategy '{other}'. Proceeding with 'default'.");
            GzipStrategy::Default
        }
    };
    let wanted = config.get_number(SECTION, "gzip compression level", 3);
    let gzip_level = wanted.clamp(1, 9);
    if gzip_level != wanted {
        tracing::error!(
            "Invalid compression level {wanted}. Valid levels are 1 (fastest) to 9 (best ratio). Proceeding with \
             level {gzip_level}."
        );
    }

    Web {
        idle_timeout_seconds: idle,
        first_request_timeout_seconds: first,
        respect_do_not_track,
        x_frame_options: (!frame.is_empty()).then_some(frame),
        connections,
        dashboard,
        mcp,
        badges,
        registry,
        streaming,
        netdata_conf,
        management,
        gzip,
        gzip_strategy,
        gzip_level: gzip_level as u32,
    }
}

/// `web server threads`.
pub fn query_threads(config: &Config, profile: Profile, cpus: usize) -> usize {
    let per_cpu = if profile == Profile::Parent { 2 } else { 1 };
    let wanted = (cpus * per_cpu).max(6);
    let value = config.get_number(SECTION, "web server threads", wanted as i64);
    if value >= 1 {
        return value as usize;
    }
    tracing::error!("[web].web server threads needs to be at least 1. Overwriting it.");
    config.set_number(SECTION, "web server threads", 1);
    1
}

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
    config.get(SECTION, "default port", &PORT_DEFAULT.to_string())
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
        mode(&self.config) != Mode::None
    }

    /// The threads of the web server.
    pub fn web_limits(&self) -> nd_http::Limits {
        nd_http::Limits {
            threads: query_threads(&self.config, self.profile, self.threads.cpus),
            stack_size: usize::try_from(self.threads.stack_size).unwrap_or(1 << 20),
            ..nd_http::Limits::default()
        }
    }

    /// `[web]`, for the server.
    pub fn web_server(&self) -> nd_http::Config {
        let config = &self.config;
        let security = security(config, &self.directories.config);
        let listen = listen(config);
        warn_of_unverified(config);
        let web = load(config);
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
