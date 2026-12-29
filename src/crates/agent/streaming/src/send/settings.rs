// SPDX-License-Identifier: GPL-3.0-or-later
use nd_stream_proto::conf::StreamConf;
use nd_text::{PrefixMode, SimplePattern, pattern::Separators};

use super::address::{self, Address};

/// Where a host is sent, and what of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Route {
    /// A list of parents, as in `destination` and `proxy destination`.
    pub destination: String,
    pub api_key: String,
    /// All when it is None.
    pub send_charts_matching: Option<String>,
}

impl Route {
    /// That of the hosts collected here. None when streaming is off.
    pub fn of(conf: &StreamConf) -> Option<Self> {
        if !conf.enabled {
            return None;
        }
        Some(Self {
            destination: conf.destination.clone()?,
            api_key: conf.api_key.clone()?,
            send_charts_matching: conf.send_charts_matching.clone(),
        })
    }
    pub(crate) fn addresses(&self) -> Vec<Address> {
        address::parse_list(&self.destination)
    }
    pub(crate) fn pattern(&self) -> Option<SimplePattern> {
        let list = self.send_charts_matching.as_deref()?;
        if list.trim() == "*" {
            return None;
        }
        Some(SimplePattern::new(
            list,
            Separators::Whitespace,
            PrefixMode::Exact,
            true,
        ))
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub stream: StreamConf,
    /// Threads that answer the requests for history, and so the number of answers made at once.
    pub replication_threads: usize,
    /// Send the charts of the anomaly detection too.
    pub anomaly_charts: bool,
}
