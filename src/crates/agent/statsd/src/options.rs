// SPDX-License-Identifier: GPL-3.0-or-later
//! The `[statsd]` section of `netdata.conf`.

use nd_config::Config;
use nix::sys::resource::{Resource, getrlimit};

/// `gaps on ... (delete...)`: whether the private chart of a silent metric stops being collected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gaps {
    pub gauges: bool,
    pub counters: bool,
    pub meters: bool,
    pub timers: bool,
    pub histograms: bool,
    pub sets: bool,
    pub dictionaries: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// `update every (flushInterval)`, in seconds. The caller gives at least that of the daemon.
    pub update_every: u32,
    /// `create private charts for metrics matching`, a simple pattern.
    pub private_charts_matching: String,
    /// `max private charts hard limit`.
    pub max_private_charts: usize,
    /// `set charts as obsolete after`, in seconds; zero never does.
    pub obsolete_after: u32,
    /// `decimal detail`: gauges and timers keep `1/detail`.
    pub decimal_detail: i64,
    /// `disconnect idle tcp clients after`, in seconds; zero never does.
    pub tcp_idle_timeout: u32,
    /// `private charts hidden`.
    pub private_charts_hidden: bool,
    /// `histograms and timers percentile (percentThreshold)`, 0 to 100.
    pub percentile: f64,
    /// `dictionaries max unique dimensions`.
    pub dictionary_max_unique: usize,
    /// `add dimension for number of events received`.
    pub events_dimension: bool,
    pub gaps: Gaps,
    /// `statsd server max TCP sockets`.
    pub max_tcp_sockets: usize,
    pub bind_to: String,
    pub default_port: u16,
    /// `listen backlog`.
    pub listen_backlog: i32,
    /// Whether the daemon charts itself (`pulse`), which adds the `netdata.statsd_*` charts.
    pub internal_charts: bool,
}

impl Default for Options {
    fn default() -> Self {
        let files = getrlimit(Resource::RLIMIT_NOFILE).map_or(1024, |(soft, _)| soft);
        Self {
            update_every: 1,
            private_charts_matching: "*".into(),
            max_private_charts: 1000,
            obsolete_after: 0,
            decimal_detail: 1000,
            tcp_idle_timeout: 600,
            private_charts_hidden: false,
            percentile: 95.0,
            dictionary_max_unique: 200,
            events_dimension: false,
            gaps: Gaps::default(),
            max_tcp_sockets: usize::try_from(files / 4).unwrap_or(usize::MAX),
            bind_to: "udp:localhost tcp:localhost".into(),
            default_port: 8125,
            listen_backlog: 4096,
            internal_charts: true,
        }
    }
}

const SECTION: &str = "statsd";

impl Options {
    /// Reads the section, and writes back what it corrects. `least_update_every` is that of the daemon, and
    /// `internal_charts` whether it charts itself.
    pub fn load(config: &Config, least_update_every: u32, internal_charts: bool) -> Self {
        let usual = Self::default();
        let number = |name: &str, default: usize| {
            let default = i64::try_from(default).unwrap_or(i64::MAX);
            usize::try_from(config.get_number(SECTION, name, default)).unwrap_or(0)
        };
        let seconds = |name: &str, default: u32| {
            let value = config.get_duration_seconds(SECTION, name, default.into());
            u32::try_from(value).unwrap_or(default)
        };
        let gaps = |name: &str| config.get_bool(SECTION, name, false);

        let least = least_update_every;
        let mut update_every = seconds("update every (flushInterval)", least);
        if update_every < least {
            tracing::error!(
                "STATSD: minimum flush interval {update_every} given, but the minimum is the update every of \
                 netdata. Using {least}"
            );
            update_every = least;
            config.set_duration_seconds(SECTION, "update every (flushInterval)", least.into());
        }
        // the order of the fields is that of the options in /netdata.conf
        Self {
            update_every,
            private_charts_matching: config.get(
                SECTION,
                "create private charts for metrics matching",
                "*",
            ),
            max_private_charts: number("max private charts hard limit", usual.max_private_charts),
            obsolete_after: seconds("set charts as obsolete after", 0),
            decimal_detail: config
                .get_number(SECTION, "decimal detail", usual.decimal_detail)
                .max(1),
            tcp_idle_timeout: seconds("disconnect idle tcp clients after", usual.tcp_idle_timeout),
            private_charts_hidden: config.get_bool(SECTION, "private charts hidden", false),
            percentile: config.get_double(
                SECTION,
                "histograms and timers percentile (percentThreshold)",
                usual.percentile,
            ),
            dictionary_max_unique: number(
                "dictionaries max unique dimensions",
                usual.dictionary_max_unique,
            ),
            events_dimension: config.get_bool(
                SECTION,
                "add dimension for number of events received",
                false,
            ),
            gaps: Gaps {
                gauges: gaps("gaps on gauges (deleteGauges)"),
                counters: gaps("gaps on counters (deleteCounters)"),
                meters: gaps("gaps on meters (deleteMeters)"),
                sets: gaps("gaps on sets (deleteSets)"),
                histograms: gaps("gaps on histograms (deleteHistograms)"),
                timers: gaps("gaps on timers (deleteTimers)"),
                dictionaries: gaps("gaps on dictionaries (deleteDictionaries)"),
            },
            max_tcp_sockets: number("statsd server max TCP sockets", usual.max_tcp_sockets),
            listen_backlog: i32::try_from(config.get_number(
                SECTION,
                "listen backlog",
                usual.listen_backlog.into(),
            ))
            .unwrap_or(usual.listen_backlog),
            default_port: u16::try_from(config.get_number(
                SECTION,
                "default port",
                usual.default_port.into(),
            ))
            .unwrap_or(usual.default_port),
            bind_to: config.get(SECTION, "bind to", &usual.bind_to),
            internal_charts,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_file_gives_the_defaults() {
        let config = Config::new();
        assert_eq!(Options::load(&config, 1, true), Options::default());
    }

    #[test]
    fn the_charts_are_not_flushed_more_often_than_the_daemon_collects() {
        let config = Config::new();
        config.set(SECTION, "update every (flushInterval)", "1");
        assert_eq!(Options::load(&config, 5, true).update_every, 5);
        let shown = config.get_duration_seconds(SECTION, "update every (flushInterval)", 0);
        assert_eq!(shown, 5);
    }
}
