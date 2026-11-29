//! Links between Netdata engines.
//!
//! A link is one TCP connection between the engines of two neighbouring nodes.
//! The child's engine dials the parent's agent port; the agent recognises the
//! opening and passes the connection, still unread, to its engine. On the wire,
//! in order:
//!
//! 1. the opening, [`OPENING`], written by the dialler;
//! 2. TLS 1.3, when the stream to that parent uses TLS; the acceptor tells by
//!    peeking one byte;
//! 3. the setup exchange: the dialler's [`pb::LinkHello`] and the acceptor's
//!    [`pb::LinkAnswer`], each a 4-byte big-endian length and a protobuf
//!    message of at most [`MAX_SETUP_MESSAGE`] bytes.
//!
//! [`dial_setup`] and [`accept_setup`] run these steps and return an
//! [`Established`] link. [`dial`] and [`accept`] go on to the lanes: yamux
//! over the stream, the acceptor as its server, one lane opened by each side.
//! On the lane it opened an engine is the gRPC client, on the other one the
//! gRPC server; the result is a running [`Link`]. The schema is
//! `proto/link.proto`; `src/generated/` holds the code generated from it.
//!
//! An engine offers its gRPC services through [`Services`]: a service is
//! added only together with the [`Callers`] it accepts (this engine's parent,
//! its children, or any neighbour), and the serving side refuses every other
//! caller before the handler runs. There is no way to add a service without
//! saying who may call it.
//!
//! Calls go through [`Link::channel`], a [`LinkChannel`] that gives every call
//! a request id. A failed call's status becomes one of seven [`CallError`]
//! outcomes: the link was lost, the node is unreachable, the far side
//! refused, the deadline passed, the call was cancelled, the far engine does
//! not have the service or method, or the service answered with its own
//! error. The serving side gives handlers the [`Caller`] and the
//! [`RequestId`], and ends a call whose deadline passed, streams included;
//! [`with_deadline`] does the same on the caller's side.
//!
//! A [`Manager`] owns the links of one engine. It adopts the links it
//! accepts ([`Manager::accept`]), keeps one link dialled to a target that it
//! follows ([`Manager::follow`]), redialling with a backoff, and hands out
//! the channel of the link to a peer ([`Manager::channel`]). A link belongs
//! to one streaming relation: the manager holds at most one dialled link,
//! whose peer is the engine's parent, and at most one accepted link per
//! machine GUID; a second link from a peer is refused as busy. Two engines
//! that dial each other keep two links, one per direction.
//!
//! [`Manager::call`] makes one call to a node within a time, and repeats it
//! where that is safe: a call that was never delivered
//! ([`CallError::Unreachable`]) is tried again until the time is used, a
//! call whose link was lost ([`CallError::LinkLost`]) only when the caller
//! marked it [`Repeat::Safe`], nothing else. Every attempt takes a channel
//! again, so a node that moved is followed, and carries the same request id
//! and the time left. [`Manager::each`] makes the same call to each node of
//! a list and returns one outcome per node, in order. [`Manager::below`]
//! lists the nodes below this one, as the [`Router`] knows them.
//!
//! A handler finds the [`Manager`] of its link in the request's extensions,
//! when the link has one, and the call's [`Deadline`] when the caller set a
//! time; [`Manager::local`] tells it which node it serves. The manager in a
//! request does not own the links: once the engine drops its own manager or
//! shuts it down, the links close and every call through the request's copy
//! is unreachable at once.
//!
//! A call names the node that must serve it, in the metadata key
//! [`TARGET_KEY`]. [`Manager::channel`] reaches a node through the link the
//! node dialled, or the link the next hop its [`Router`] names dialled, or
//! else the link the engine dialled to that node. An engine that
//! is not the target passes the HTTP/2 request on to the next hop as it came,
//! adding itself to the call's path ([`PATH_KEY`]); nothing is decoded or
//! held. It passes a call only when the call came from its own parent and
//! the target is below it, so a passed call has only travelled down, and the
//! handler's [`Caller`] names the node where it started. An engine's own
//! answer about a call it could not deliver carries [`RELAY_KEY`], which
//! [`CallError`] reads as unreachable or link lost.

use std::fmt;

mod account;
mod call;
mod channel;
mod config;
mod io;
mod lane;
mod limit;
mod link;
mod manager;
mod route;
mod serve;
mod services;
mod setup;
mod tls;

#[cfg(feature = "lab")]
pub mod census;
#[cfg(feature = "lab")]
pub mod lab;

#[cfg(test)]
mod tests;

pub use call::{
    CallError, Deadline, PATH_KEY, RELAY_KEY, RELAY_LINK_LOST, RELAY_UNREACHABLE, REQUEST_ID_KEY,
    Repeat, RequestId, TARGET_KEY, WithDeadline, with_deadline,
};
pub use channel::LinkChannel;
pub use config::LinkConfig;
pub use io::LinkIo;
pub use link::{Caller, Closed, LaneError, Link, accept, dial};
pub use manager::{AdoptError, DialTarget, Manager, ManagerConfig, PeerLink};
pub use route::{NoRoutes, NodeBelow, Router};
pub use services::{Callers, Services};
pub use setup::{
    AcceptError, AcceptTls, Admission, DialError, DialTls, Established, Refusal, RefusalKind,
    accept_setup, dial_setup,
};
pub use tls::{TlsConfigError, TrustPolicy, client_config, server_config};

/// Messages of the setup exchange, generated from `proto/link.proto`.
pub mod pb {
    include!("generated/netdata.engine.link.v1.rs");
}

/// The link version this crate speaks.
pub const VERSION: u32 = 1;

/// The first eight bytes of every link: the byte the agent recognises, then a
/// tag naming the layout of everything that follows.
pub const OPENING: [u8; 8] = [0x1E, b'N', b'D', b'L', b'I', b'N', b'K', b'1'];

/// The largest setup message, without its length prefix.
pub const MAX_SETUP_MESSAGE: usize = 64 * 1024;

/// This node, as it introduces itself to the far side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalNode {
    pub machine_guid: String,
    pub hostname: String,
}

/// The node at the far end of a link, as it introduced itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerNode {
    pub machine_guid: String,
    pub hostname: String,
}

/// Who dialled the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The far node dialled us: it is our child.
    Accepted,
    /// We dialled the far node: it is our parent.
    Dialled,
}

/// A stream API key. Neither `Debug` nor `Display` prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> ApiKey {
        ApiKey(key.into())
    }

    /// The key itself, for the one place that must check or send it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey([REDACTED])")
    }
}

impl fmt::Display for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

// Written by hand (the generator skips it) so the API key is never printed.
impl fmt::Debug for pb::LinkHello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkHello")
            .field("version_min", &self.version_min)
            .field("version_max", &self.version_max)
            .field("machine_guid", &self.machine_guid)
            .field("hostname", &self.hostname)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}
