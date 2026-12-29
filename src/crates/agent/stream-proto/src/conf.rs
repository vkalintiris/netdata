// SPDX-License-Identifier: GPL-3.0-or-later
//! `stream.conf` as typed structs (`stream-conf.c`). The caller reads the file and offers its sections through
//! [`ConfLookup`]; the values are read here as `inicfg` reads them, and old option names are still understood.
//!
//! [`StreamConf::load`] gives the settings of this agent; [`StreamConf::receiver`] the settings for one child.

use std::collections::BTreeMap;

use nd_base::{DbMode, Seconds};
use nd_text::number::str2ll_encoded;
use nd_text::{duration, size};

use crate::compression::{CompressionLevels, CompressionOrder};

mod values;

use values::{boolean, duration_seconds};

/// The section of this agent's own settings. It is never an API key.
const STREAM: &str = "stream";

const NANOSECONDS_PER_SECOND: u64 = 1_000_000_000;

/// The health log of a day is kept, whatever the configuration says.
const HEALTH_LOG_AT_LEAST: Seconds = 86400;

/// The sections and options of a loaded `stream.conf`. Names are case sensitive; values come without surrounding
/// spaces.
pub trait ConfLookup {
    /// The value as written, possibly empty.
    fn get(&self, section: &str, name: &str) -> Option<&str>;
    fn has_section(&self, section: &str) -> bool;
    fn sections(&self) -> Vec<&str>;
}

/// A [`ConfLookup`] in memory.
#[derive(Clone, Debug, Default)]
pub struct ConfSections(BTreeMap<String, BTreeMap<String, String>>);

impl ConfSections {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&mut self, section: &str, name: &str, value: &str) {
        self.0
            .entry(section.to_string())
            .or_default()
            .insert(name.to_string(), value.to_string());
    }
}

impl ConfLookup for ConfSections {
    fn get(&self, section: &str, name: &str) -> Option<&str> {
        self.0.get(section)?.get(name).map(String::as_str)
    }

    fn has_section(&self, section: &str) -> bool {
        self.0.contains_key(section)
    }

    fn sections(&self) -> Vec<&str> {
        self.0.keys().map(String::as_str).collect()
    }
}

/// The names an option had before, in the order the migration tries them.
fn old_names(section: &str, name: &str) -> &'static [&'static str] {
    match name {
        "timeout" if section == STREAM => &["timeout seconds"],
        "reconnect delay" if section == STREAM => &["reconnect delay seconds"],
        "db" => &["default memory mode", "memory mode", "db mode"],
        "retention" => &["default history", "history"],
        "proxy enabled" => &["default proxy enabled"],
        "proxy destination" => &["default proxy destination"],
        "proxy api key" => &["default proxy api key"],
        "proxy send charts matching" => &["default proxy send charts matching"],
        "health log retention" => &["default health log history", "health log history"],
        "replication period" => &["seconds to replicate"],
        "replication step" => &["seconds per replication step"],
        "postpone alerts on connect" => &[
            "default postpone alarms on connect seconds",
            "postpone alarms on connect seconds",
        ],
        "health enabled" => &["health enabled by default"],
        "buffer size" => &["buffer size bytes"],
        _ => &[],
    }
}

/// The value of an option under its name, or under an old one.
fn option<'a>(conf: &'a impl ConfLookup, section: &str, name: &str) -> Option<&'a str> {
    conf.get(section, name).or_else(|| {
        old_names(section, name)
            .iter()
            .find_map(|old| conf.get(section, old))
    })
}

fn number(value: Option<&str>, default: i64) -> i64 {
    value.map_or(default, |v| str2ll_encoded(v.as_bytes()))
}

fn flag(conf: &impl ConfLookup, section: &str, name: &str, default: bool) -> bool {
    option(conf, section, name).map_or(default, boolean)
}

fn duration(conf: &impl ConfLookup, section: &str, name: &str, default: Seconds) -> Seconds {
    option(conf, section, name)
        .and_then(duration_seconds)
        .unwrap_or(default)
}

/// `update every` of a machine section. The default comes from the child: `inicfg` stores it as the option's text
/// and reads that back, which drops its sign, and what is still negative becomes 1.
fn update_every(conf: &impl ConfLookup, machine_guid: &str, default: i32) -> i32 {
    let value = match option(conf, machine_guid, "update every") {
        None => default.wrapping_abs(),
        Some(value) => duration_seconds(value).map_or(default, |v| v as i32),
    };
    if value < 0 { 1 } else { value }
}

/// Whether a child may never use `api_key`.
pub fn api_key_is_reserved(api_key: &str) -> bool {
    api_key == STREAM
}

/// Whether the section is of `kind`, `api` or `machine`; one without a `type` is.
pub fn section_is_of_type(conf: &impl ConfLookup, section: &str, kind: &str) -> bool {
    let actual = conf.get(section, "type").unwrap_or(kind);
    let actual = if actual.is_empty() { "unknown" } else { actual };
    actual == kind
}

/// The `enabled` option of an API key or machine section.
pub fn section_is_enabled(conf: &impl ConfLookup, section: &str, default: bool) -> bool {
    conf.get(section, "enabled").map_or(default, boolean)
}

/// The `allow from` simple pattern of an API key or machine section. `None` when the list holds no pattern, such as
/// an empty one: `simple_pattern_create()` then makes nothing to match and every client is allowed.
pub fn allow_from<'a>(conf: &'a impl ConfLookup, section: &str) -> Option<&'a str> {
    let list = conf.get(section, "allow from").unwrap_or("*");
    list.split([' ', '\t', '\r', '\n', '\x0b', '\x0c'])
        .any(|word| !matches!(word, "" | "!" | "\\" | "!\\"))
        .then_some(list)
}

fn is_uuid(section: &str) -> bool {
    section.len() == 36 && uuid::Uuid::try_parse(section).is_ok()
}

fn is_enabled_api_key(conf: &impl ConfLookup, section: &str) -> bool {
    conf.get(section, "type").is_none_or(|t| t == "api")
        && conf.get(section, "enabled").is_some_and(boolean)
}

/// Whether some API key with the form of a UUID is enabled, which makes this agent a parent.
pub fn is_parent(conf: &impl ConfLookup) -> bool {
    conf.sections()
        .into_iter()
        .any(|s| is_uuid(s) && is_enabled_api_key(conf, s))
}

/// How many enabled API keys are not UUIDs, for a warning that does not name them.
pub fn api_keys_not_uuid(conf: &impl ConfLookup) -> usize {
    conf.sections()
        .into_iter()
        .filter(|s| *s != STREAM && !is_uuid(s) && is_enabled_api_key(conf, s))
        .count()
}

/// Whether some enabled section asks for dbengine.
pub fn needs_dbengine(conf: &impl ConfLookup) -> bool {
    conf.sections().into_iter().any(|s| {
        s != STREAM
            && conf.get(s, "enabled").is_some_and(boolean)
            && option(conf, s, "db") == Some("dbengine")
    })
}

/// Replication as a parent does it. The global values come from `[db]` of `netdata.conf`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replication {
    pub enabled: bool,
    pub period: Seconds,
    pub step: Seconds,
}

impl Default for Replication {
    fn default() -> Self {
        Self {
            enabled: true,
            period: 86400,
            step: 3600,
        }
    }
}

/// What `[stream]` takes from the rest of the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamDefaults {
    /// The profiles of parents and small devices use [`CompressionLevels::FASTEST`].
    pub compression_levels: CompressionLevels,
    /// The certificate check of the daemon as a whole.
    pub verify_certificate: bool,
}

impl Default for StreamDefaults {
    fn default() -> Self {
        Self {
            compression_levels: CompressionLevels::default(),
            verify_certificate: true,
        }
    }
}

/// The `[stream]` section: how this agent sends to a parent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamConf {
    /// Off also when enabled without a destination or an API key; see [`Self::incomplete`].
    pub enabled: bool,
    /// Sending is asked for, but `destination` or `api key` is empty.
    pub incomplete: bool,
    pub destination: Option<String>,
    pub api_key: Option<String>,
    pub send_charts_matching: Option<String>,
    pub buffer_max_size: u32,
    pub reconnect_delay_s: Seconds,
    pub timeout_s: Seconds,
    pub default_port: u16,
    pub initial_clock_resync_iterations: u16,
    pub compression_enabled: bool,
    pub compression_levels: CompressionLevels,
    pub verify_certificate: bool,
    pub ca_path: Option<String>,
    pub ca_file: Option<String>,
}

/// An empty value is no value.
fn text(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

impl StreamConf {
    /// `stream_conf_load()`.
    pub fn load(conf: &impl ConfLookup, defaults: &StreamDefaults) -> Self {
        let get = |name| option(conf, STREAM, name);
        let string = |name, default: &str| text(get(name).unwrap_or(default));

        let mut enabled = flag(conf, STREAM, "enabled", false);
        let destination = string("destination", "");
        let api_key = string("api key", "");
        let incomplete = enabled && (destination.is_none() || api_key.is_none());
        enabled &= !incomplete;

        let default_buffer = 10 * 1024 * 1024;
        let mut buffer_max_size = get("buffer size")
            .and_then(|v| size::parse(v, "B"))
            .map(|parsed| parsed.value)
            .unwrap_or(default_buffer) as u32;
        // the old name is read again as a plain number when both are written
        if conf.get(STREAM, "buffer size").is_some() {
            let again = number(
                conf.get(STREAM, "buffer size bytes"),
                i64::from(buffer_max_size),
            );
            buffer_max_size = again as u32;
        }

        let levels = defaults.compression_levels;
        let level = |name, default: i32| number(get(name), i64::from(default)) as i32;

        Self {
            enabled,
            incomplete,
            destination,
            api_key,
            send_charts_matching: string("send charts matching", "*"),
            buffer_max_size,
            reconnect_delay_s: Seconds::from(duration(conf, STREAM, "reconnect delay", 15) as u32)
                .max(5),
            timeout_s: Seconds::from(duration(conf, STREAM, "timeout", 300) as i32),
            default_port: number(get("default port"), 19999) as u16,
            initial_clock_resync_iterations: number(get("initial clock resync iterations"), 60)
                as u16,
            compression_enabled: flag(conf, STREAM, "enable compression", true),
            compression_levels: CompressionLevels {
                zstd: level("zstd compression level", levels.zstd),
                lz4: level("lz4 compression acceleration", levels.lz4),
                brotli: level("brotli compression level", levels.brotli),
                gzip: level("gzip compression level", levels.gzip),
            },
            verify_certificate: !flag(
                conf,
                STREAM,
                "ssl skip certificate verification",
                !defaults.verify_certificate,
            ),
            ca_path: get("CApath").and_then(text),
            ca_file: get("CAfile").and_then(text),
        }
    }

    /// The settings for the child `machine_guid` that came with `api_key` (`stream_conf_receiver_config`). The section
    /// of the machine wins over that of the key.
    pub fn receiver(
        &self,
        conf: &impl ConfLookup,
        api_key: &str,
        machine_guid: &str,
        defaults: &ReceiverDefaults,
    ) -> ReceiverConf {
        let either =
            |name| option(conf, machine_guid, name).or_else(|| option(conf, api_key, name));
        let flag =
            |name, default| flag(conf, machine_guid, name, flag(conf, api_key, name, default));
        let duration = |name, default| {
            duration(
                conf,
                machine_guid,
                name,
                duration(conf, api_key, name, default),
            )
        };
        let string = |name, default: &Option<String>| match either(name) {
            Some(value) => text(value),
            None => default.clone(),
        };

        let mut mode = either("db").map_or(defaults.db_mode, DbMode::from_name);
        let dbengine_unavailable = mode == DbMode::DbEngine && !defaults.dbengine_enabled;
        if dbengine_unavailable {
            mode = defaults.db_mode;
        }

        let history = number(
            option(conf, api_key, "retention"),
            i64::from(defaults.history_entries),
        );
        let history = number(option(conf, machine_guid, "retention"), history) as i32;

        let health = |section, default| {
            option(conf, section, "health enabled")
                .map_or(default, |v| HealthMode::parse(v, default))
        };
        let health = health(
            machine_guid,
            health(
                api_key,
                if defaults.health_enabled {
                    HealthMode::Enabled
                } else {
                    HealthMode::Disabled
                },
            ),
        );

        let compression = flag("enable compression", self.compression_enabled);

        ReceiverConf {
            db_mode: mode,
            dbengine_unavailable,
            history_entries: history.max(5),
            health,
            health_delay_s: duration("postpone alerts on connect", 60),
            health_log_retention_s: duration(
                "health log retention",
                Seconds::from(defaults.health_log_retention_s),
            )
            .clamp(HEALTH_LOG_AT_LEAST, Seconds::from(u32::MAX))
                as u32,
            update_every: update_every(conf, machine_guid, defaults.update_every),
            proxy_enabled: flag("proxy enabled", self.enabled),
            proxy_destination: string("proxy destination", &self.destination),
            proxy_api_key: string("proxy api key", &self.api_key),
            proxy_send_charts_matching: string(
                "proxy send charts matching",
                &self.send_charts_matching,
            ),
            replication: Replication {
                enabled: flag("enable replication", defaults.replication.enabled),
                period: duration("replication period", defaults.replication.period),
                step: duration("replication step", defaults.replication.step),
            },
            compression_enabled: compression,
            compression_order: either("compression algorithms order")
                .filter(|_| compression)
                .map_or_else(CompressionOrder::default, CompressionOrder::parse),
            keepalive: Keepalive::resolve(conf, api_key, machine_guid),
        }
    }
}

/// What the settings of a child take from the rest of the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceiverDefaults {
    pub db_mode: DbMode,
    pub dbengine_enabled: bool,
    pub history_entries: i32,
    pub health_enabled: bool,
    /// `health log retention` of `[health]` in `netdata.conf`.
    pub health_log_retention_s: u32,
    /// From the handshake, or that of the parent when the child sent none.
    pub update_every: i32,
    pub replication: Replication,
}

/// Whether a parent runs health for a child: `auto` only while it is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthMode {
    Disabled,
    Enabled,
    Auto,
}

impl HealthMode {
    /// The words are case sensitive; others give the default.
    fn parse(value: &str, default: Self) -> Self {
        match value {
            "yes" | "true" | "on" => Self::Enabled,
            "no" | "false" | "off" => Self::Disabled,
            "auto" | "on demand" => Self::Auto,
            _ => default,
        }
    }
}

/// The TCP keepalive of a child's connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keepalive {
    /// Half the fastest collection interval seen on the connection.
    Auto,
    Off,
    /// Idle seconds, 30 to 3600.
    Idle(u32),
}

impl Keepalive {
    fn resolve(conf: &impl ConfLookup, api_key: &str, machine_guid: &str) -> Self {
        let name = "tcp keepalive idle";
        conf.get(machine_guid, name)
            .or_else(|| conf.get(api_key, name))
            .map_or(Self::Auto, Self::parse)
    }

    /// `stream_conf_parse_receiver_keepalive()`. What cannot be read means [`Self::Auto`].
    pub fn parse(value: &str) -> Self {
        if value.eq_ignore_ascii_case("auto") || value.trim_start().starts_with('-') {
            return Self::Auto;
        }
        let ns = match duration::parse(value, "s", "ns") {
            Some(ns) if ns >= 0 => ns as u64,
            _ => return Self::Auto,
        };
        if ns == 0 {
            return if values::is_explicit_zero(value) {
                Self::Off
            } else if values::has_ago_suffix(value) {
                Self::Auto
            } else {
                Self::Idle(30)
            };
        }
        Self::Idle(ns.div_ceil(NANOSECONDS_PER_SECOND).clamp(30, 3600) as u32)
    }
}

/// How a parent treats one child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverConf {
    pub db_mode: DbMode,
    /// dbengine was asked for but is not running; `db_mode` is the default instead.
    pub dbengine_unavailable: bool,
    pub history_entries: i32,
    pub health: HealthMode,
    pub health_delay_s: Seconds,
    pub health_log_retention_s: u32,
    pub update_every: i32,
    pub proxy_enabled: bool,
    pub proxy_destination: Option<String>,
    pub proxy_api_key: Option<String>,
    pub proxy_send_charts_matching: Option<String>,
    pub replication: Replication,
    pub compression_enabled: bool,
    pub compression_order: CompressionOrder,
    pub keepalive: Keepalive,
}

#[cfg(test)]
mod tests;
