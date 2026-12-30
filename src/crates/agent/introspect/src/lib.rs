// SPDX-License-Identifier: GPL-3.0-or-later
//! The functions in which the agent shows itself: `netdata-streaming`, `topology:streaming` and
//! `netdata-metrics-cardinality`.
//!
//! The daemon builds an [`Introspection`] and calls [`register`] on the functions of the local host. The data come from
//! the model, the catalogue of contexts, and two traits: [`Streams`] (which [`Streaming`] implements over
//! `nd-streaming`) and [`Facts`] for what no crate below knows.
//!
//! `netdata-api-calls` and `bearer_get_token`, the other functions of the daemon itself, are not here.

#![forbid(unsafe_code)]

mod cardinality;
mod facts;
mod nodes;
mod streaming;
mod table;
mod topology;

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nd_contexts::Catalogue;
use nd_functions::{
    Access, Definition, HostFunctions, Invocation, Origin, Reply, access_from_name, local, status,
};
use nd_model::{Chart, Hosts};

pub use facts::{Alerts, Facts, Health, MlMetrics, Streaming, Streams};

/// Where the functions take what they show.
pub struct Introspection {
    pub hosts: Arc<Hosts>,
    pub contexts: Arc<Catalogue<Chart>>,
    pub streams: Arc<dyn Streams>,
    pub facts: Arc<dyn Facts>,
}

/// True when the caller does not wait any more. The functions look at it between hosts, contexts and rows.
pub type Stop<'a> = &'a dyn Fn() -> bool;

/// The work ended because nobody waits for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped;

/// One function of the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    Streaming,
    Topology,
    Cardinality,
}

impl Function {
    pub const ALL: [Self; 3] = [Self::Streaming, Self::Topology, Self::Cardinality];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Streaming => "netdata-streaming",
            Self::Topology => "topology:streaming",
            Self::Cardinality => "netdata-metrics-cardinality",
        }
    }

    pub const fn help(self) -> &'static str {
        match self {
            Self::Streaming => streaming::HELP,
            Self::Topology => topology::HELP,
            Self::Cardinality => cardinality::HELP,
        }
    }

    /// Who may call it. What names other nodes and their addresses is for members who may see sensitive data.
    pub fn access(self) -> Access {
        let names: &[&str] = match self {
            Self::Streaming | Self::Topology => &["signed-in", "same-space", "sensitive-data"],
            Self::Cardinality => &["anonymous-data"],
        };
        let all = names.iter().map(|name| access_from_name(name).0);
        Access(all.fold(0, |all, one| all | one))
    }
}

impl Introspection {
    /// The body of the answer. `command` is the name of the function and its arguments, `now` is in microseconds since
    /// the epoch. It blocks, for long with many hosts or metrics.
    pub fn answer(
        &self,
        function: Function,
        command: &str,
        now: u64,
        stop: Stop<'_>,
    ) -> Result<Vec<u8>, Stopped> {
        match function {
            Function::Streaming => streaming::answer(self, now, stop),
            Function::Topology => topology::answer(self, command, now, stop),
            Function::Cardinality => cardinality::answer(self, command, now, stop),
        }
    }
}

fn now_us() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| u64::try_from(now.as_micros()).unwrap_or(u64::MAX))
}

/// The arguments of a command, without the name of the function.
fn arguments(command: &str) -> impl Iterator<Item = &str> {
    command
        .split_whitespace()
        .skip(1)
        .map(|word| word.trim_matches(['"', '\'']))
}

/// Registers the three functions on the functions of the agent itself. `false` when they are closed.
pub fn register(introspection: &Arc<Introspection>, host: &HostFunctions) -> bool {
    Function::ALL.into_iter().all(|function| {
        let definition = Definition {
            name: function.name().as_bytes(),
            help: function.help().as_bytes(),
            tags: b"top",
            timeout_s: 10,
            priority: 101,
            version: 0,
            access: function.access(),
        };
        let introspection = introspection.clone();
        let provider = local(move |call: &Invocation| {
            // nobody else ends a function of the daemon that takes too long
            let timeout = Duration::from_secs(u64::try_from(call.timeout_s).unwrap_or(0));
            let deadline = Instant::now() + timeout;
            let stop = || call.cancelled.is_cancelled() || Instant::now() >= deadline;
            match introspection.answer(function, &call.command, now_us(), &stop) {
                Ok(body) => Reply::json(status::OK, body),
                Err(Stopped) if call.cancelled.is_cancelled() => {
                    Reply::error(status::CLIENT_CLOSED_REQUEST, "Request cancelled")
                }
                Err(Stopped) => Reply::error(status::GATEWAY_TIMEOUT, "Request timed out"),
            }
        });
        host.register(Origin::Daemon, definition, provider)
    })
}
