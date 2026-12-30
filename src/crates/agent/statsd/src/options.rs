// SPDX-License-Identifier: GPL-3.0-or-later
//! The `[statsd]` section of `netdata.conf`, already read.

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
