// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/stream_info`: a child asks its possible parents how much they have of it, to choose one.

use std::sync::Arc;

use uuid::Uuid;

use super::pretty;
use crate::host::{Host, Hosts};
use crate::{ApiError, Call, Caller, Operation, Reply};

/// What the agent has of a node. The words are read by children: those of `rrdhost-status.c`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildStatus {
    /// `initializing` or `online`.
    pub db_status: &'static str,
    /// `stale` or `live`.
    pub db_liveness: &'static str,
    /// `localhost`, `virtual`, `child` or `archived`.
    pub ingest_type: &'static str,
    /// `archived`, `initializing`, `replicating`, `online` or `offline`.
    pub ingest_status: &'static str,
    /// The time its data covers.
    pub first: u64,
    pub last: u64,
}

pub trait StreamState: Send + Sync + 'static {
    /// Children that are connected now.
    fn receivers(&self) -> usize;
    /// `false` while the agent is too busy to take another child.
    fn accepts_children(&self) -> bool;
    fn status(&self, host: &Host) -> Option<ChildStatus>;
}

pub struct StreamInfo {
    pub hosts: Arc<dyn Hosts>,
    pub streams: Arc<dyn StreamState>,
}

impl Operation for StreamInfo {
    /// The machine GUID of the child.
    type Request = Option<String>;

    fn parse(&self, call: &Call<'_>) -> Result<Option<String>, ApiError> {
        Ok(call.params.string("machine_guid"))
    }

    fn run(&self, _: &Caller<'_>, guid: &Option<String>) -> Result<Reply, ApiError> {
        let status = guid
            .as_deref()
            .and_then(|guid| self.hosts.by_guid(guid))
            .and_then(|host| self.streams.status(&host));
        let code = if status.is_some() { 200 } else { 404 };

        let mut json = pretty();
        json.member_add_uint64("version", 1);
        json.member_add_uint64("status", code.into());
        json.member_add_string("host_id", self.hosts.localhost().machine_guid.to_string());
        json.member_add_uint64("nodes", self.hosts.all().len() as u64);
        json.member_add_uint64("receivers", self.streams.receivers() as u64);
        // children compare it to spread over equal parents
        let nonce = Uuid::new_v4().as_u128() as u32;
        json.member_add_uint64("nonce", nonce.into());
        if let Some(s) = status {
            let away = matches!(s.ingest_status, "archived" | "offline");
            let ingest_status = if away && !self.streams.accepts_children() {
                // the child comes back later instead of connecting now
                "initializing"
            } else {
                s.ingest_status
            };
            json.member_add_string("db_status", s.db_status);
            json.member_add_string("db_liveness", s.db_liveness);
            json.member_add_string("ingest_type", s.ingest_type);
            json.member_add_string("ingest_status", ingest_status);
            json.member_add_uint64("first_time_s", s.first);
            json.member_add_uint64("last_time_s", s.last);
        }
        Ok(Reply::json(json.finalize()).code(code))
    }
}
