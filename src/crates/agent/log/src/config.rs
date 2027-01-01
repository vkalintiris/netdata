// SPDX-License-Identifier: GPL-3.0-or-later
//! The `[logs]` section of netdata.conf: the values the daemon reads there, and what they mean.

use std::path::{Path, PathBuf};

use crate::flood::FloodLimit;
use crate::types::{Facility, Format, Priority, Source};

/// The options of `[logs]` as text. The daemon starts from [`Settings::defaults`] and puts the values of
/// netdata.conf over them.
#[derive(Clone, Debug)]
pub struct Settings {
    /// `facility`
    pub facility: String,
    /// `level`
    pub level: String,
    /// `logs flood protection period`, in seconds.
    pub flood_period: u32,
    /// `logs to trigger flood protection`
    pub flood_logs: u32,
    /// `daemon`, as `[options,...@]output`.
    pub daemon: String,
    /// `collector`
    pub collector: String,
    /// `access`
    pub access: String,
    /// `health`
    pub health: String,
    /// `[cloud] conversation log file`. The daemon writes to this source only with `conversation log = yes`.
    pub aclk: String,
    /// The host prefix, for a daemon in a container that sees the host under a directory.
    pub host_prefix: String,
    /// A journal socket to use instead of searching for one.
    pub journal_socket: Option<PathBuf>,
    /// The socket of syslog.
    pub syslog_socket: PathBuf,
    /// Sends the stderr of the process to the collector log, when that is a file.
    pub redirect_stderr: bool,
    /// The process is a plugin: what says nothing else has the source `collector`, not `daemon`.
    pub is_plugin: bool,
}

impl Settings {
    /// `stderr_is_journal` says that stderr is the stream that `JOURNAL_STREAM` names; `level` is `NETDATA_LOG_LEVEL`.
    pub fn defaults(log_dir: &str, stderr_is_journal: bool, level: Option<&str>) -> Self {
        let output = |file: &str| {
            if stderr_is_journal {
                "journal".to_owned()
            } else {
                format!("{log_dir}/{file}")
            }
        };
        Self {
            facility: "daemon".to_owned(),
            level: level
                .map_or(Priority::Info, Priority::from_name)
                .name()
                .to_owned(),
            flood_period: FloodLimit::default().period,
            flood_logs: FloodLimit::default().logs,
            daemon: output("daemon.log"),
            collector: output("collector.log"),
            access: format!("{log_dir}/access.log"),
            health: output("health.log"),
            aclk: format!("{log_dir}/aclk.log"),
            host_prefix: String::new(),
            journal_socket: None,
            syslog_socket: PathBuf::from(nd_sys::unix::SYSLOG_SOCKET),
            redirect_stderr: false,
            is_plugin: false,
        }
    }

    /// Those of a plugin, from the variables that [`Logger::child_env`](crate::Logger::child_env) gave it. Plugins log to
    /// the journal, syslog or stderr.
    pub fn of_plugin(variable: impl Fn(&str) -> Option<String>, stderr_is_journal: bool) -> Self {
        let number =
            |name: &str| variable(name).map(|text| nd_text::number::str2u(text.as_bytes()));
        let method = match variable("NETDATA_LOG_METHOD").as_deref() {
            Some(known @ ("journal" | "syslog" | "stderr")) => known.to_owned(),
            _ if stderr_is_journal => "journal".to_owned(),
            _ => "stderr".to_owned(),
        };
        let output = match variable("NETDATA_LOG_FORMAT").as_deref() {
            Some(format @ ("json" | "journal" | "logfmt")) => format!("{format}@{method}"),
            _ => method,
        };
        let limit = FloodLimit::default();
        Self {
            facility: variable("NETDATA_SYSLOG_FACILITY").unwrap_or_else(|| "daemon".to_owned()),
            flood_period: number("NETDATA_ERRORS_THROTTLE_PERIOD").unwrap_or(limit.period),
            flood_logs: number("NETDATA_ERRORS_PER_PERIOD").unwrap_or(limit.logs),
            daemon: output.clone(),
            collector: output.clone(),
            access: output.clone(),
            health: output.clone(),
            aclk: output,
            host_prefix: variable("NETDATA_HOST_PREFIX").unwrap_or_default(),
            journal_socket: variable("NETDATA_SYSTEMD_JOURNAL_PATH").map(PathBuf::from),
            is_plugin: true,
            ..Self::defaults("", false, variable("NETDATA_LOG_LEVEL").as_deref())
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Output {
    Off,
    Journal,
    Syslog,
    Stdout,
    Stderr,
    File(PathBuf),
}

impl Output {
    /// The method plugins are told to use: they can only share the journal, syslog or stderr.
    pub(crate) fn plugin_method(&self) -> Option<&'static str> {
        match self {
            Self::Journal => Some("journal"),
            Self::Syslog => Some("syslog"),
            Self::Stderr => Some("stderr"),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SourceConfig {
    pub(crate) output: Output,
    pub(crate) format: Format,
    pub(crate) level: Priority,
    pub(crate) flood: Option<FloodLimit>,
}

#[derive(Clone, Debug)]
pub(crate) struct Config {
    sources: [SourceConfig; 5],
    pub(crate) facility: Facility,
    pub(crate) flood: FloodLimit,
    pub(crate) host_prefix: String,
    pub(crate) journal_socket: Option<PathBuf>,
    pub(crate) syslog_socket: PathBuf,
    pub(crate) redirect_stderr: bool,
    /// Of what says nothing else, and of the logger itself.
    pub(crate) own_source: Source,
}

impl Config {
    /// What is in effect before netdata.conf is read: everything to stderr.
    pub(crate) fn early() -> Self {
        let source = |s: Source| SourceConfig {
            output: Output::Stderr,
            format: Format::Logfmt,
            level: match s {
                Source::Access | Source::Aclk | Source::Health => Priority::Debug,
                Source::Collector | Source::Daemon => Priority::Info,
            },
            flood: s.flood_protected().then(FloodLimit::default),
        };
        Self {
            sources: Source::ALL.map(source),
            facility: Facility::default(),
            flood: FloodLimit::default(),
            host_prefix: String::new(),
            journal_socket: None,
            syslog_socket: PathBuf::from(nd_sys::unix::SYSLOG_SOCKET),
            redirect_stderr: false,
            own_source: Source::Daemon,
        }
    }

    pub(crate) fn source(&self, source: Source) -> &SourceConfig {
        let [access, aclk, collector, daemon, health] = &self.sources;
        match source {
            Source::Access => access,
            Source::Aclk => aclk,
            Source::Collector => collector,
            Source::Daemon => daemon,
            Source::Health => health,
        }
    }

    /// Also returns the complaints about what was not understood, to be logged.
    pub(crate) fn parse(settings: &Settings) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        let level = Priority::from_name(&settings.level);
        let flood = FloodLimit {
            logs: settings.flood_logs,
            period: settings.flood_period,
        };
        let sources = Source::ALL.map(|source| {
            let text = match source {
                Source::Access => &settings.access,
                Source::Aclk => &settings.aclk,
                Source::Collector => &settings.collector,
                Source::Daemon => &settings.daemon,
                Source::Health => &settings.health,
            };
            let mut config = SourceConfig {
                output: Output::Off,
                format: Format::Logfmt,
                level,
                flood: source.flood_protected().then_some(flood),
            };
            parse_source(source, text, &mut config, &mut errors);
            config
        });
        let config = Self {
            sources,
            facility: Facility::from_name(&settings.facility),
            flood,
            host_prefix: settings.host_prefix.clone(),
            journal_socket: settings.journal_socket.clone(),
            syslog_socket: settings.syslog_socket.clone(),
            redirect_stderr: settings.redirect_stderr,
            own_source: if settings.is_plugin {
                Source::Collector
            } else {
                Source::Daemon
            },
        };
        (config, errors)
    }
}

/// `[option,option=value,...@]output`
fn parse_source(
    source: Source,
    setting: &str,
    config: &mut SourceConfig,
    errors: &mut Vec<String>,
) {
    let (options, output) = setting.rsplit_once('@').unwrap_or(("", setting));
    for option in options.split(',') {
        let option = option.trim_start_matches('=');
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, value.trim_start_matches('=')),
            None => (option, ""),
        };
        match name {
            "" => {}
            "logfmt" => config.format = Format::Logfmt,
            "json" => config.format = Format::Json,
            "journal" => config.format = Format::Journal,
            "level" if !value.is_empty() => config.level = Priority::from_name(value),
            "protection" if !value.is_empty() => {
                let limit = parse_protection(value, errors);
                if source.flood_protected() {
                    config.flood = limit;
                }
            }
            _ => errors.push(format!(
                "Error while parsing configuration of log source '{}'. In config '{setting}', '{name}' is not \
                 understood.",
                source.name()
            )),
        }
    }
    config.output = match output {
        "" | "none" | "off" => Output::Off,
        "journal" => Output::Journal,
        "syslog" => Output::Syslog,
        "stderr" => Output::Stderr,
        "stdout" => Output::Stdout,
        // the collectors inherit stderr, the rest of the daemon has stdout
        "system" if source == Source::Collector => Output::Stderr,
        "system" => Output::Stdout,
        path => Output::File(Path::new(path).to_path_buf()),
    };
}

/// `off`, `none` or `<logs>[/<duration>]`
fn parse_protection(value: &str, errors: &mut Vec<String>) -> Option<FloodLimit> {
    if value == "off" || value == "none" {
        return None;
    }
    let (logs, period) = match value.split_once('/') {
        Some((logs, period)) => (logs, Some(period)),
        None => (value, None),
    };
    let default = FloodLimit::default().period;
    let period = match period {
        None => default,
        Some(text) => nd_text::duration::parse_seconds(text)
            .and_then(|s| u32::try_from(s).ok())
            .unwrap_or_else(|| {
                errors.push(format!("Error while parsing period '{text}'"));
                default
            }),
    };
    Some(FloodLimit {
        logs: nd_text::number::str2u(logs.as_bytes()),
        period,
    })
}

#[cfg(test)]
mod tests;
