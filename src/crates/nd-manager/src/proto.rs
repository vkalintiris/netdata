// SPDX-License-Identifier: GPL-3.0-or-later

//! Messages between the manager and the processes it starts.
//!
//! A channel is a `SOCK_SEQPACKET` socket the child inherits as fd [`CHANNEL_FD`]. One request is one packet with four
//! descriptors: stdin, stdout, stderr and a stream socket for this request's status. The manager writes one JSON
//! [`Status`] per line on the status socket. Closing it, or shutting down its write side, asks the manager to stop the
//! program.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CHANNEL_FD: i32 = 3;
pub const CHANNEL_ENV: &str = "NETDATA_MANAGER_FD";
pub const MAX_REQUEST: usize = 64 * 1024;
pub const REQUEST_FDS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Started {
        pid: i32,
    },
    /// The program was not started.
    Refused {
        reason: String,
    },
    /// `wait_status` is as `waitpid(2)` reports it.
    Exited {
        wait_status: i32,
    },
}
