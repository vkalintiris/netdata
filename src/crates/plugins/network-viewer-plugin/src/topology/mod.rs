// SPDX-License-Identifier: GPL-3.0-or-later
//! The Function `topology:network-connections`: the sockets as a graph of processes and the hosts that they talk to.
//!
//! ```text
//! words and payload ──▶ options
//! sockets ──▶ activity ──▶ graph ──▶ answer
//!             who runs     actors     JSON, with
//!             and talks    and links  its types
//! ```
//!
//! | Module | Is about |
//! |---|---|
//! | `options`, `parameters` | what the caller can choose |
//! | `activity` | processes, their conversations, and the addresses of others |
//! | `owners` | who is on the other side within this host |
//! | `identity` | the ids of actors, which must never change |
//! | `graph`, `labels` | the rules: what is an actor, what is a link, what belongs to them |
//! | `types`, `modal` | how the dashboard and the Cloud treat all that |
//! | `compact`, `columns` | tables |
//! | `answer` | the whole answer |

mod activity;
mod answer;
mod columns;
mod compact;
mod graph;
mod identity;
mod labels;
mod modal;
mod options;
mod owners;
mod parameters;
mod types;

use std::time::{SystemTime, UNIX_EPOCH};

use local_sockets::{Query, Socket};
use nd_plugin::{Answer, Call};
use user_names::Names;

use crate::{
    functions::{Cgroups, Placements, Sources, placements},
    host::Host,
    limits::{Limits, Stop},
};
use activity::Activity;
use answer::{Data, Envelope};
use graph::{Graph, Input};
use options::Options;

pub const NAME: &str = "topology:network-connections";
pub const HELP: &str = "Shows live network-connections topology with self/process/endpoint actors and ownership/socket links.";

const TOO_LARGE: &str = "Topology response exceeded the producer size budget.";

pub fn answer(sources: &Sources, call: &Call) -> Answer {
    let payload = call.payload.as_deref();
    answer_within(sources, &call.arguments, payload, &Limits::of(call))
}

pub fn answer_within(
    sources: &Sources,
    words: &[String],
    payload: Option<&[u8]>,
    limits: &Limits<'_>,
) -> Answer {
    let options = match Options::parse(words, payload) {
        Ok(options) => options,
        Err(error) => return Answer::error(400, &error),
    };
    if options.is_info {
        return finish(limits.write(&Envelope::new(None)));
    }
    let snapshot = match sources.scan(&query(&options)) {
        Ok(snapshot) => snapshot,
        Err(error) => return Answer::error(500, &format!("cannot read the sockets: {error}")),
    };
    let at = SystemTime::now().duration_since(UNIX_EPOCH);
    if let Err(stop) = limits.check() {
        return finish(Err(stop));
    }
    let cgroups = sources.cgroups(&snapshot.sockets);
    let mut placements = placements(&snapshot.sockets, &cgroups, &sources.users);
    sources.own.name_groups(&mut placements);
    let found = Found {
        sockets: &snapshot.sockets,
        own_namespace: snapshot.own_namespace,
        placements,
        cgroups,
        host: &sources.host(),
        users: &sources.users,
        at: at.map_or(0, |at| at.as_micros() as u64),
    };
    finish(render(&found, &options, limits))
}

fn finish(json: Result<Vec<u8>, Stop>) -> Answer {
    match json {
        Ok(json) => Answer::json(json, answer::EVERY.into()),
        Err(stop) => stop.answer(TOO_LARGE),
    }
}

/// All that the graph is made of.
struct Found<'a> {
    sockets: &'a [Socket],
    own_namespace: u64,
    placements: Placements,
    cgroups: Cgroups,
    host: &'a Host,
    users: &'a Names,
    /// When the sockets were read, in microseconds since the epoch.
    at: u64,
}

fn render(found: &Found<'_>, options: &Options, limits: &Limits<'_>) -> Result<Vec<u8>, Stop> {
    let activity = Activity::of(
        found.sockets,
        found.own_namespace,
        options.directions,
        found.users,
        limits,
    )?;
    let graph = Graph::of(&Input {
        activity: &activity,
        placements: &found.placements,
        cgroups: &found.cgroups,
        host: found.host,
        options,
        limits,
    })?;
    let data = Data::new(&graph, &activity, found.host, options, found.at);
    limits.write(&Envelope::new(Some(data)))
}

/// Listeners are always read: without them nobody knows which side of a connection is the server.
fn query(options: &Options) -> Query {
    let (directions, protocols) = (options.directions, options.protocols);
    Query {
        tcp4: protocols.ipv4_tcp,
        tcp6: protocols.ipv6_tcp,
        udp4: protocols.ipv4_udp,
        udp6: protocols.ipv6_udp,
        directions: local_sockets::Directions {
            listen: true,
            inbound: directions.inbound,
            outbound: directions.outbound,
            local: directions.inbound || directions.outbound,
        },
        ..Query::everything()
    }
}

#[cfg(test)]
mod tests;
