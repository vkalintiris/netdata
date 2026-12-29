// SPDX-License-Identifier: GPL-3.0-or-later
use std::time::Duration;

use nd_base::Seconds;
use nd_stream_proto::conf::{ConfSections, ReceiverConf, ReceiverDefaults, StreamConf};

use crate::send::Route;

#[derive(Clone, Debug)]
pub struct Settings {
    /// All of `stream.conf`: the sections of the API keys and of the machines are looked up for each child.
    pub conf: ConfSections,
    pub stream: StreamConf,
    pub defaults: ReceiverDefaults,
    /// `accept a streaming request every`; zero when there is no limit.
    pub accept_every: Seconds,
    /// Threads that read the children, decompress and store. All children share them.
    pub threads: usize,
}

/// Fixed times of the protocol. Tests shorten them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Times {
    /// A connection without traffic for so long makes room when its child comes again.
    pub stale: Duration,
    /// A child without traffic is gone after this, or after two of its longest intervals.
    pub idle: Duration,
    /// Replication without any progress for so long is broken.
    pub replication: Duration,
    /// How often a connection is checked.
    pub check: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            stale: Duration::from_secs(30),
            idle: Duration::from_secs(600),
            replication: Duration::from_secs(600),
            check: Duration::from_secs(1),
        }
    }
}

/// Where the host of a child goes from here. None when this daemon keeps it.
pub(super) fn route(conf: &ReceiverConf) -> Option<Route> {
    if !conf.proxy_enabled {
        return None;
    }
    Some(Route {
        destination: conf.proxy_destination.clone()?,
        api_key: conf.proxy_api_key.clone()?,
        send_charts_matching: conf.proxy_send_charts_matching.clone(),
    })
}
