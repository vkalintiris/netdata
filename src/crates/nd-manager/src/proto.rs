// SPDX-License-Identifier: GPL-3.0-or-later

//! Messages between the manager and the processes it starts.
//!
//! A channel is a `SOCK_SEQPACKET` socket the child inherits as fd [`CHANNEL_FD`]. One request is one packet with these
//! descriptors: stdin, stdout, stderr, a Unix stream socket for this request's status, then as many more as the policy
//! allows the program, which it gets as fd 3 and upwards. The manager writes one JSON [`Status`] per line on the status
//! socket. Closing it, or shutting down its write side, asks the manager to stop the program.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CHANNEL_FD: i32 = 3;
pub const CHANNEL_ENV: &str = "NETDATA_MANAGER_FD";
/// The names a process may ask for, separated by spaces. Set together with [`CHANNEL_ENV`].
pub const PROGRAMS_ENV: &str = "NETDATA_MANAGER_PROGRAMS";
pub const MAX_REQUEST: usize = 64 * 1024;
/// The descriptors every request has.
pub const REQUEST_FDS: usize = 4;
/// The most a policy entry can allow beyond [`REQUEST_FDS`].
pub const MAX_EXTRA_FDS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Variables the policy does not list for the program are ignored, so a caller can send all it has.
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
