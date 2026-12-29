// SPDX-License-Identifier: GPL-3.0-or-later
//! What the two directions of a host share: the path it takes through the agents, and the identities that travel with it.

use nd_base::Seconds;
use nd_model::{Host, Hosts};
use nd_stream_proto::{
    Capabilities,
    path::{OwnEntry, PathEntry, StreamPath},
};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{Agent, Features};

/// One for each host, whether or not it is received or sent.
#[derive(Debug, Default)]
pub struct Link {
    path: Mutex<StreamPath>,
    claims: Mutex<Claims>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Claims {
    origin: Option<Uuid>,
    parent: Option<Uuid>,
}

impl Link {
    /// Reads or changes the agents of the path. Do not call the model with it: this holds a lock.
    pub fn path<T>(&self, with: impl FnOnce(&mut StreamPath) -> T) -> T {
        with(&mut self.path.lock())
    }
    /// The claim id of the agent that collects the host, as its child told. For the local host it is that of this agent.
    pub fn claim_of_origin(&self) -> Option<Uuid> {
        self.claims.lock().origin
    }
    /// True when it changed: then the parent must learn of it.
    pub fn set_claim_of_origin(&self, claim: Option<Uuid>) -> bool {
        std::mem::replace(&mut self.claims.lock().origin, claim) != claim
    }
    /// The claim id of the parent, while connected. An agent that is not claimed shows it.
    pub fn claim_of_parent(&self) -> Option<Uuid> {
        self.claims.lock().parent
    }
    pub(crate) fn set_claim_of_parent(&self, claim: Option<Uuid>) -> bool {
        std::mem::replace(&mut self.claims.lock().parent, claim) != claim
    }

    /// The path as it is sent and shown, with the entry of this agent as it is now.
    pub fn path_json(
        &self,
        host: &Host,
        agent: &Agent,
        features: Features,
        now: Seconds,
    ) -> String {
        let own = own_entry(host, agent, features, now);
        self.path.lock().to_json(&own)
    }
}

fn own_entry(host: &Host, agent: &Agent, features: Features, now: Seconds) -> PathEntry {
    let hosts = host.hosts.upgrade();
    let us = hosts.as_deref().and_then(Hosts::localhost);
    let hostname = us.as_ref().map(|us| us.info().hostname.clone());
    let info = host.info();
    let is_local = host.is_localhost || host.is_virtual();
    let has_child = !is_local && host.is_online();
    PathEntry::own(&OwnEntry {
        hostname: hostname.as_deref().unwrap_or_default(),
        host_id: us.as_ref().map_or(Uuid::nil(), |us| us.machine_guid),
        node_id: us
            .and_then(|us| us.node_id.load_full())
            .map_or(Uuid::nil(), |id| *id),
        claim_id: agent.claim_id.unwrap_or_default(),
        start_time_ms: agent.start_time_ms,
        shutdown_time_ms: agent.shutdown_time_ms,
        capabilities: Capabilities::ours(if features.ml {
            Capabilities::empty()
        } else {
            Capabilities::ML_MODELS
        }),
        receiver: has_child.then(|| (info.system.hops, host.last_connected())),
        is_local,
        agent_start: agent.started,
        ephemeral: info.ephemeral,
        virtual_host: host.is_virtual(),
        health: features.health,
        ml: features.ml,
        first_time: host.status(now, agent.started).first_time,
    })
}
