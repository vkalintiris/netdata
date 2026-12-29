// SPDX-License-Identifier: GPL-3.0-or-later
//! What users see about a host. Streaming, machine learning, health and dynamic configuration add their own parts.

use std::sync::atomic::Ordering;

use nd_base::Seconds;
use nd_storage::Retention;

use crate::{Host, HostFlags};

/// Charts whose history is being sent or received.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Replicating {
    pub now: u32,
    /// How many there were at the start.
    pub started: u32,
}

impl Replicating {
    /// In percent. NaN when nobody knows how many there were.
    pub fn completion(&self) -> f64 {
        match self {
            Self { now: 0, .. } => 100.0,
            Self { now, started } if started < now => f64::NAN,
            Self { now, started } => f64::from(started - now) * 100.0 / f64::from(*started),
        }
    }
}

/// What the subsystems above the model know of a host: contexts the retention and the counts, streaming the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostData {
    pub retention: Option<Retention>,
    /// Everything with retention.
    pub metrics: u64,
    pub instances: u64,
    pub contexts: u64,
    pub collected_metrics: u64,
    pub collected_instances: u64,
    pub collected_contexts: u64,
    pub receiving: Replicating,
    pub sending: Replicating,
    /// Connected to a parent.
    pub is_streaming: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestStatus {
    Archived,
    Initializing,
    Replicating,
    Online,
    Offline,
}

impl IngestStatus {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Archived => "archived",
            Self::Initializing => "initializing",
            Self::Replicating => "replicating",
            Self::Online => "online",
            Self::Offline => "offline",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IngestType {
    Localhost,
    Virtual,
    Child,
    Archived,
}

impl IngestType {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Localhost => "localhost",
            Self::Virtual => "virtual",
            Self::Child => "child",
            Self::Archived => "archived",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostStatus {
    /// Queries can be answered. Otherwise the database is still `initializing`.
    pub is_database_online: bool,
    /// New samples arrive: `live`, not `stale`.
    pub is_live: bool,
    /// Zero when unknown.
    pub first_time: Seconds,
    /// Now for a host that is online; zero when unknown.
    pub last_time: Seconds,
    pub ingest: IngestStatus,
    pub ingest_type: IngestType,
    /// When it got this status.
    pub since: Seconds,
    /// How many daemons its samples passed through.
    pub hops: i16,
    pub data: HostData,
}

impl Host {
    /// `started` is when this daemon did.
    pub fn status(&self, now: Seconds, started: Seconds) -> HostStatus {
        let data = self
            .hosts
            .upgrade()
            .map(|hosts| hosts.hooks.host_data(self))
            .unwrap_or_default();
        let flags = self.flags();
        let is_online = self.is_online();
        let is_virtual = flags.contains(HostFlags::VIRTUAL);

        let first_time = data.retention.map_or(0, |has| has.first);
        let stored_last = data.retention.map_or(0, |has| has.last);
        let last_time = if is_online { now } else { stored_last };
        let is_database_online = first_time != 0
            && last_time != 0
            && !flags.contains(HostFlags::PENDING_CONTEXT_LOAD)
            && data.metrics != 0
            && data.instances != 0
            && data.contexts != 0;

        let changed = self.last_connected().max(self.last_disconnected());
        let (ingest, since) = if is_online {
            if !is_database_online {
                (IngestStatus::Initializing, changed)
            } else if self.is_localhost || is_virtual {
                (IngestStatus::Online, started)
            } else if data.receiving.now > 0 || data.collected_metrics == 0 {
                (IngestStatus::Replicating, changed)
            } else {
                (IngestStatus::Online, changed)
            }
        } else if self.connections.load(Ordering::Relaxed) == 0 {
            (IngestStatus::Archived, stored_last)
        } else {
            (IngestStatus::Offline, changed)
        };
        let (ingest_type, hops) = if self.is_localhost {
            (IngestType::Localhost, 0)
        } else if is_virtual {
            (IngestType::Virtual, 1)
        } else if flags.contains(HostFlags::COLLECTOR_ONLINE) {
            (IngestType::Child, self.info().system.hops)
        } else {
            (IngestType::Archived, self.info().system.hops)
        };
        HostStatus {
            is_database_online,
            is_live: ingest == IngestStatus::Online,
            first_time,
            last_time,
            ingest,
            ingest_type,
            since: if since == 0 { started } else { since },
            hops,
            data,
        }
    }
}
