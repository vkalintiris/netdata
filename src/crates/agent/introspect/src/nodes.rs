// SPDX-License-Identifier: GPL-3.0-or-later
//! One look at each host, which both streaming functions show: what `rrdhost_status()` gives in C.

use std::{net::SocketAddr, sync::Arc, sync::atomic::Ordering, time::SystemTime};

use nd_base::Seconds;
use nd_model::{Host, HostInfo, HostStatus, IngestStatus, IngestType};
use nd_stream_proto::{Capabilities, handshake::HandshakeReason, path::PathEntry};

use crate::{Health, Introspection, MlMetrics, Stop, Stopped};

/// The addresses of one connection.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Peers {
    pub local: Option<SocketAddr>,
    pub remote: Option<SocketAddr>,
}

/// How a child sends a host here.
#[derive(Debug)]
pub(crate) struct Inbound {
    pub connections: u32,
    pub reason: HandshakeReason,
    pub peers: Peers,
    pub tls: bool,
    pub capabilities: Capabilities,
    pub replicating: u32,
    /// In percent; zero without a connection.
    pub completion: f64,
    /// Samples refused since the daemon started; none for a host that no child sent.
    pub refused: Option<u64>,
}

/// How a host is sent to a parent.
#[derive(Debug)]
pub(crate) struct Outbound {
    pub status: &'static str,
    pub since: Seconds,
    pub reason: HandshakeReason,
    pub connections: u32,
    pub hops: i16,
    pub peers: Peers,
    pub tls: bool,
    pub compression: bool,
    pub capabilities: Capabilities,
    pub replicating: u32,
    pub completion: f64,
    /// Data, metadata, replication, functions.
    pub traffic: [u64; 4],
    /// The last answer of each parent.
    pub attempts: Vec<&'static str>,
    /// Microseconds since the epoch.
    pub last_attempt: Option<u64>,
}

pub(crate) struct Node {
    pub host: Arc<Host>,
    pub info: Arc<HostInfo>,
    pub status: HostStatus,
    pub inbound: Inbound,
    pub outbound: Outbound,
    pub health: Health,
    pub ml: Option<MlMetrics>,
    /// The stored stream path; empty when nobody asked for it.
    pub path: Vec<PathEntry>,
}

impl Node {
    pub fn guid(&self) -> uuid::Uuid {
        self.host.machine_guid
    }
    pub fn node_id(&self) -> Option<uuid::Uuid> {
        let id = self.host.node_id.load().as_deref().copied();
        id.filter(|id| !id.is_nil())
    }
    pub fn is_virtual(&self) -> bool {
        self.host.is_virtual()
    }

    pub fn ml_status(&self) -> &'static str {
        match (self.ml, self.status.ingest) {
            (None, _) => "disabled",
            (Some(_), IngestStatus::Offline | IngestStatus::Archived) => "offline",
            (Some(_), _) => "online",
        }
    }
    pub fn health_status(&self) -> &'static str {
        match self.health {
            Health::Disabled => "disabled",
            Health::Initializing => "initializing",
            Health::Online(_) => "online",
        }
    }
    pub fn alerts(&self) -> crate::Alerts {
        match self.health {
            Health::Online(alerts) => alerts,
            _ => crate::Alerts::default(),
        }
    }

    /// How much attention it wants: a node that should be there and is not, or that does not reach its parent.
    pub fn severity(&self) -> &'static str {
        if self.info.ephemeral {
            "normal"
        } else if matches!(
            self.status.ingest,
            IngestStatus::Offline | IngestStatus::Archived
        ) {
            "critical"
        } else if self.outbound.status == "offline"
            && self.outbound.reason != HandshakeReason::NO_DESTINATION
        {
            "warning"
        } else {
            "normal"
        }
    }

    /// There is something of it in the database.
    pub fn has_retention(&self) -> bool {
        self.status.first_time != 0 || self.status.last_time != 0 || self.has_counts()
    }
    pub fn has_counts(&self) -> bool {
        let data = &self.status.data;
        data.metrics != 0 || data.instances != 0 || data.contexts != 0
    }
    /// The samples are collected by this daemon, so no connection brings them.
    pub fn is_collected_here(&self) -> bool {
        matches!(
            self.status.ingest_type,
            IngestType::Localhost | IngestType::Virtual
        )
    }
}

fn micros(time: SystemTime) -> u64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

impl Introspection {
    fn node(&self, host: Arc<Host>, now: Seconds, started: Seconds, with_path: bool) -> Node {
        let info = host.info().clone();
        let status = host.status(now, started);

        let received = (!host.is_localhost)
            .then(|| self.streams.inbound(&host))
            .flatten();
        let mut inbound = Inbound {
            connections: host.connections.load(Ordering::Relaxed),
            reason: received
                .as_ref()
                .map_or(HandshakeReason::NEVER, |r| r.reason),
            peers: Peers::default(),
            tls: false,
            capabilities: Capabilities::empty(),
            replicating: 0,
            completion: 0.0,
            refused: received.as_ref().map(|r| r.refused.total()),
        };
        if let Some(live) = received.and_then(|r| r.connection) {
            inbound.peers = Peers {
                local: live.ends.map(|e| e.local),
                remote: live.ends.map(|e| e.peer),
            };
            inbound.tls = live.tls;
            inbound.capabilities = live.capabilities;
            inbound.replicating = live.replicating.now;
            inbound.completion = live.replicating.completion();
        }

        let mut outbound = Outbound {
            status: "disabled",
            since: started,
            reason: HandshakeReason::NEVER,
            connections: 0,
            hops: status.hops.saturating_add(1),
            peers: Peers::default(),
            tls: false,
            compression: false,
            capabilities: Capabilities::empty(),
            replicating: 0,
            completion: 0.0,
            traffic: [0; 4],
            attempts: Vec::new(),
            last_attempt: None,
        };
        if let Some(sent) = self.streams.outbound(&host) {
            // a stream that ended with its child is offline, not one that never existed
            let ended = sent.state == nd_streaming::send::State::Disabled && sent.connections > 0;
            outbound.status = if ended {
                "offline"
            } else {
                sent.state.api_name()
            };
            // a stream that never started has the time when somebody first asked for it
            let never = sent.state == nd_streaming::send::State::Disabled && sent.connections == 0;
            if !never && sent.since != 0 {
                outbound.since = sent.since;
            }
            // any positive reason reads "CONNECTED", which is what a working stream shows
            outbound.reason = if sent.state.is_connected() {
                HandshakeReason(1)
            } else {
                sent.reason
            };
            outbound.connections = sent.connections;
            if sent.state.is_connected() {
                outbound.hops = sent.hops;
                outbound.peers = Peers {
                    local: sent.ends.map(|e| e.local),
                    remote: sent.ends.map(|e| e.peer),
                };
                outbound.tls = sent.tls;
                outbound.compression = sent.capabilities.intersects(Capabilities::COMPRESSIONS);
                outbound.capabilities = sent.capabilities;
                outbound.replicating = sent.replicating.now;
                outbound.completion = sent.replicating.completion();
            }
            let traffic = sent.traffic;
            outbound.traffic = [
                traffic.data,
                traffic.metadata,
                traffic.replication,
                traffic.functions,
            ];
            outbound.attempts = sent
                .parents
                .iter()
                .map(|p| p.last_handshake.name())
                .collect();
            let last = sent.parents.iter().filter_map(|p| p.since).max();
            outbound.last_attempt = last.map(micros).filter(|at| *at != 0);
        }

        let health = self.facts.health(&host);
        let ml = self.facts.ml(&host);
        let path = if with_path {
            self.streams.path(&host)
        } else {
            Vec::new()
        };
        Node {
            host,
            info,
            status,
            inbound,
            outbound,
            health,
            ml,
            path,
        }
    }

    /// Every host, this agent first.
    pub(crate) fn nodes(
        &self,
        now: Seconds,
        with_path: bool,
        stop: Stop<'_>,
    ) -> Result<Vec<Node>, Stopped> {
        let started = self.facts.started();
        self.hosts
            .all()
            .into_iter()
            .map(|host| {
                if stop() {
                    return Err(Stopped);
                }
                Ok(self.node(host, now, started, with_path))
            })
            .collect()
    }
}
