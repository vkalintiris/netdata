// SPDX-License-Identifier: GPL-3.0-or-later
//! One host and its connection to a parent. It exists as long as the host, whether or not it is sent.

use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use nd_base::Seconds;
use nd_model::{ChartFlags, Host, Replicating, SlotId};
use nd_plugin_proto::{
    command::JsonKind,
    write::{self, VariableKind},
};
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use parking_lot::Mutex;

use super::{
    Shared,
    chart::{ChartSlots, ChartStream, label_source},
    outbox::{ByTraffic, Outbox, Traffic},
    sending::{Run, Sending},
    status::TrafficBytes,
};
use crate::{Link, News};

/// A connection that a parent accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Session {
    /// Never zero and never used again.
    pub id: u64,
    pub capabilities: Capabilities,
}

impl Session {
    pub fn has(&self, capability: Capabilities) -> bool {
        self.capabilities.contains(capability)
    }
}

#[derive(Debug, Default)]
pub(crate) struct ReplicationCounters {
    /// Charts whose history the parent does not have yet.
    pub now: AtomicU32,
    /// Charts defined in this session.
    pub defined: AtomicU32,
    pub requests: AtomicU32,
    pub answers: AtomicU32,
}

impl ReplicationCounters {
    pub fn progress(&self) -> Replicating {
        Replicating {
            now: self.now.load(Ordering::Relaxed),
            started: self.defined.load(Ordering::Relaxed),
        }
    }
}

pub(crate) struct HostStream {
    pub shared: Arc<Shared>,
    pub host: Weak<Host>,
    pub link: Arc<Link>,
    pub outbox: Outbox,
    pub slots: ChartSlots,
    pub replication: ReplicationCounters,
    pub sending: Sending,
    /// Bytes on the wire in this connection.
    pub traffic: [AtomicU64; 4],
    /// Bytes from parents since the host exists.
    pub received: AtomicU64,
    /// Compressions that failed for this host.
    pub disabled: Mutex<Capabilities>,
    /// The tasks of an old and a new run do not overlap.
    pub turn: tokio::sync::Mutex<()>,
    /// Those who render the whole of something queue it with this lock, so that the parent gets the newest one last.
    order: Mutex<()>,
}

impl HostStream {
    pub fn of(host: &Host) -> Option<Arc<Self>> {
        host.slots.get(SlotId::StreamSender)
    }
    pub fn of_or_new(host: &Arc<Host>, shared: &Arc<Shared>) -> Arc<Self> {
        host.slots.get_or_init(SlotId::StreamSender, || {
            Arc::new(Self {
                shared: shared.clone(),
                host: Arc::downgrade(host),
                link: Arc::default(),
                outbox: Outbox::default(),
                slots: ChartSlots::default(),
                replication: ReplicationCounters::default(),
                sending: Sending::default(),
                traffic: Default::default(),
                received: AtomicU64::new(0),
                disabled: Mutex::new(Capabilities::empty()),
                turn: tokio::sync::Mutex::new(()),
                order: Mutex::new(()),
            })
        })
    }

    #[inline]
    pub fn session(&self) -> Option<Session> {
        self.outbox.session()
    }
    pub fn charts_matching(&self) -> Option<Arc<Run>> {
        self.run().filter(|run| run.pattern.is_some())
    }

    /// The counters of a connection begin.
    pub fn count_from_zero(&self) {
        for bytes in &self.traffic {
            bytes.store(0, Ordering::Relaxed);
        }
        self.replication.defined.store(0, Ordering::Relaxed);
        self.replication.requests.store(0, Ordering::Relaxed);
        self.replication.answers.store(0, Ordering::Relaxed);
    }
    pub fn traffic(&self) -> TrafficBytes {
        let [data, metadata, functions, replication] = self
            .traffic
            .each_ref()
            .map(|bytes| bytes.load(Ordering::Relaxed));
        TrafficBytes {
            data,
            metadata,
            functions,
            replication,
        }
    }

    /// Tells all who built on the connection that it is over. Only for the task whose turn it is, once for each connection, after
    /// the outbox was closed: nothing can be committed any more, so nobody marks a chart again.
    pub fn tell_end(&self, reason: HandshakeReason) {
        self.shared.reasons.count(reason);
        let Some(host) = self.host.upgrade() else {
            return;
        };
        for chart in host.charts() {
            if let Some(stream) = ChartStream::of(&chart) {
                stream.forget(&chart);
            }
        }
        let environment = &self.shared.environment;
        self.link.set_claim_of_parent(None);
        let own_id = host
            .hosts
            .upgrade()
            .and_then(|hosts| hosts.localhost())
            .map_or(uuid::Uuid::nil(), |us| us.machine_guid);
        let is_shorter = self
            .link
            .path(|path| path.parent_disconnected(own_id, host.is_localhost));
        if is_shorter {
            environment.tell_child(&host, News::Path);
        }
        environment.tell_child(&host, News::NodeId);
    }

    /// Everything that is not a chart.
    pub fn introduce(&self, host: &Host, session: Session) {
        self.send_variables(host, session);
        self.send_path(host, session);
        self.send_claim(host, session);
        self.send_labels(host, session);
        self.send_functions(host, session);
    }
    fn send_whole(&self, session: Session, render: impl FnOnce(&mut Vec<u8>)) {
        let _order = self.order.lock();
        let mut out = Vec::new();
        render(&mut out);
        // it fails when the session ended; the next one gets everything
        let _ = self.outbox.commit(session.id, Traffic::Metadata, &out);
    }
    fn send_variables(&self, host: &Host, session: Session) {
        self.send_whole(session, |out| {
            for (name, value) in host.variables.all() {
                write::variable(out, VariableKind::Host, name.as_bytes(), value);
            }
        });
    }
    pub fn send_variable(&self, name: &str, value: f64, session: Session) {
        self.send_whole(session, |out| {
            write::variable(out, VariableKind::Host, name.as_bytes(), value);
        });
    }
    pub fn send_path(&self, host: &Host, session: Session) {
        if session.has(Capabilities::PATHS) {
            self.send_whole(session, |out| {
                let environment = &self.shared.environment;
                let json = self.link.path_json(
                    host,
                    &environment.agent(),
                    environment.features(host),
                    wall_seconds(),
                );
                write::json(out, JsonKind::StreamPath, json.as_bytes());
            });
        }
    }
    pub fn send_claim(&self, host: &Host, session: Session) {
        if session.has(Capabilities::CLAIM) {
            self.send_whole(session, |out| {
                let claim = if host.is_localhost || host.is_virtual() {
                    self.shared.environment.agent().claim_id
                } else {
                    self.link.claim_of_origin()
                };
                let claim = claim.map(|id| id.to_string()).unwrap_or_default();
                write::claimed_id(out, host.machine_guid_text.as_bytes(), &claim);
            });
        }
    }
    pub fn send_labels(&self, host: &Host, session: Session) {
        if session.has(Capabilities::HLABELS) {
            self.send_whole(session, |out| {
                for label in host.labels().iter() {
                    let source = label_source(label.source);
                    write::host_label(out, label.name.as_bytes(), source, label.value.as_bytes());
                }
                write::overwrite_labels(out);
            });
        }
    }
    pub fn send_functions(&self, host: &Host, session: Session) {
        if !session.has(Capabilities::FUNCTIONS) {
            return;
        }
        if let Some(calls) = self.shared.environment.calls(host) {
            self.send_whole(session, |out| {
                *out = calls.host.stream_update(
                    session.has(Capabilities::FUNCTION_DEL),
                    session.has(Capabilities::DYNCFG),
                );
            });
        }
    }

    pub fn count_received(&self, bytes: usize) {
        self.received.fetch_add(bytes as u64, Ordering::Relaxed);
        let all = &self.shared.counters.received;
        all.fetch_add(bytes as u64, Ordering::Relaxed);
    }
    pub fn count_traffic(&self, bytes: ByTraffic) {
        for (total, bytes) in self.traffic.iter().zip(bytes) {
            total.fetch_add(bytes, Ordering::Relaxed);
        }
    }
}

/// Charts that a child replicates to us are complete only when it finished.
pub(crate) fn is_receiving_history(flags: ChartFlags) -> bool {
    flags.contains(ChartFlags::RECEIVER_REPLICATION_IN_PROGRESS)
}

pub(crate) fn wall_seconds() -> Seconds {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().cast_signed())
}
