// SPDX-License-Identifier: GPL-3.0-or-later
//! `[web]` and the registry's access list.

use std::path::{Path, PathBuf};

use nd_text::SimplePattern;
use nd_text::pattern::{PrefixMode, Separators};

use super::profile::Profile;
use crate::Config;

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
    /// Zero accepts streaming requests as they come.
    pub streaming_rate_seconds: i64,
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
fn access(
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
    let streaming_rate = seconds("accept a streaming request every", 0);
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
    let registry = access(
        config,
        "registry",
        ("allow from", "allow by dns"),
        "*",
        "heuristic",
    );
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
        streaming_rate_seconds: streaming_rate,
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
