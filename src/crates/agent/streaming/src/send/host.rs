// SPDX-License-Identifier: GPL-3.0-or-later
//! One host and its connection to a parent. It exists as long as the host, whether or not it is sent.

use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use nd_base::Seconds;
use nd_model::{ChartFlags, Host, HostFlags, Replicating, SlotId};
use nd_plugin_proto::{
    command::JsonKind,
    write::{self, VariableKind},
};
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use nd_text::SimplePattern;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

use super::{
    Shared,
    chart::{ChartSlots, ChartStream, label_source},
    connect::Ends,
    outbox::{ByTraffic, Outbox, Traffic},
    parents::{ParentStatus, Parents},
    settings::Route,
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

/// From the start of streaming for a host to its stop.
pub(crate) struct Run {
    pub route: Route,
    pub pattern: Option<SimplePattern>,
    pub parents: Mutex<Parents>,
    pub stop: CancellationToken,
    reason: AtomicI32,
}

impl Run {
    pub fn end(&self, reason: HandshakeReason) {
        self.reason.store(reason.0, Ordering::Relaxed);
        self.stop.cancel();
    }
    pub fn reason(&self) -> HandshakeReason {
        HandshakeReason(self.reason.load(Ordering::Relaxed))
    }
}

/// How far the host is on its way to a parent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stage {
    #[default]
    Off,
    /// Until the next try.
    Offline,
    /// Others connect first.
    Pending,
    Connecting,
    NoDestination,
    /// The last choice of a parent failed.
    Failed,
    Connected,
}

#[derive(Clone, Debug)]
pub(crate) struct Report {
    pub stage: Stage,
    pub since: Seconds,
    pub reason: HandshakeReason,
    pub hops: i16,
    pub ends: Option<Ends>,
    pub destination: String,
    pub tls: bool,
    pub connections: u32,
    /// The connection whose end is not told yet, zero when there is none.
    pub session: u64,
    /// The parents as they were when the stream was stopped.
    pub stopped_parents: Vec<ParentStatus>,
}

impl Report {
    pub fn enter(&mut self, stage: Stage, reason: HandshakeReason) {
        if self.stage != stage {
            self.since = wall_seconds();
        }
        self.stage = stage;
        self.reason = reason;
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
    /// The session of which a bug lost an answer: it has to end, so that the parent asks again.
    pub broken: AtomicU64,
    pub report: Mutex<Report>,
    /// Bytes on the wire since the host exists.
    pub traffic: [AtomicU64; 4],
    /// Bytes from parents since the host exists.
    pub received: AtomicU64,
    /// Compressions that failed for this host.
    pub disabled: Mutex<Capabilities>,
    /// The tasks of an old and a new run do not overlap.
    pub turn: tokio::sync::Mutex<()>,
    capabilities: AtomicU32,
    run: Mutex<Option<Arc<Run>>>,
    is_running: AtomicBool,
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
                broken: AtomicU64::new(0),
                report: Mutex::new(Report {
                    stage: Stage::Off,
                    since: wall_seconds(),
                    reason: HandshakeReason::NEVER,
                    hops: 0,
                    ends: None,
                    destination: String::new(),
                    tls: false,
                    connections: 0,
                    session: 0,
                    stopped_parents: Vec::new(),
                }),
                traffic: Default::default(),
                received: AtomicU64::new(0),
                disabled: Mutex::new(Capabilities::empty()),
                turn: tokio::sync::Mutex::new(()),
                capabilities: AtomicU32::new(0),
                run: Mutex::new(None),
                is_running: AtomicBool::new(false),
                order: Mutex::new(()),
            })
        })
    }

    /// Commits of a session that ended in the meantime fail, so its capabilities cannot be mixed up with those of the next.
    #[inline]
    pub fn session(&self) -> Option<Session> {
        let id = self.outbox.session();
        (id != 0).then(|| Session {
            id,
            capabilities: Capabilities::from_bits_retain(self.capabilities.load(Ordering::Relaxed)),
        })
    }
    pub fn is_running(&self) -> bool {
        self.is_running.load(Ordering::Relaxed)
    }
    pub fn run(&self) -> Option<Arc<Run>> {
        self.run.lock().clone()
    }
    pub fn charts_matching(&self) -> Option<Arc<Run>> {
        self.run().filter(|run| run.pattern.is_some())
    }

    /// None when it already runs with these settings, or the host is gone.
    pub fn begin(self: &Arc<Self>, route: Route) -> Option<Arc<Run>> {
        let mut current = self.run.lock();
        // whoever closes says so first, and then ends each run, for which it needs the lock
        if self.shared.is_closed.load(Ordering::Acquire) {
            return None;
        }
        // It is marked before its removal is told, so either this sees the mark or `end` finds the run.
        let host = self.host.upgrade()?;
        if host.flags().contains(HostFlags::REMOVED) {
            return None;
        }
        if let Some(run) = &*current {
            if run.route == route {
                return None;
            }
            run.end(HandshakeReason::PREPARING);
        }
        let run = Arc::new(Run {
            pattern: route.pattern(),
            parents: Mutex::new(Parents::new(route.addresses(), self.shared.waits)),
            route,
            stop: CancellationToken::new(),
            reason: AtomicI32::new(HandshakeReason::NEVER.0),
        });
        *current = Some(run.clone());
        self.is_running.store(true, Ordering::Relaxed);
        self.shared.runs.fetch_add(1, Ordering::Relaxed);
        Some(run)
    }
    /// Nothing is sent after it. The task tells the end of the connection, and the task of a new run waits for that.
    pub fn end(&self, reason: HandshakeReason) {
        // held to the end, so that a run that begins meanwhile is not taken for this one
        let mut current = self.run.lock();
        self.is_running.store(false, Ordering::Relaxed);
        if let Some(run) = current.take() {
            run.end(reason);
            let parents = {
                let mut parents = run.parents.lock();
                parents.stopped(reason);
                parents.status(&self.shared.known_parents)
            };
            let mut report = self.report.lock();
            report.enter(Stage::Off, reason);
            report.stopped_parents = parents;
            self.outbox.close();
        }
    }

    pub fn stage(&self, stage: Stage, reason: HandshakeReason) {
        self.report.lock().enter(stage, reason);
    }

    /// Samples can be sent from here on.
    pub fn connect(&self, session: Session) {
        for bytes in &self.traffic {
            bytes.store(0, Ordering::Relaxed);
        }
        self.replication.defined.store(0, Ordering::Relaxed);
        self.replication.requests.store(0, Ordering::Relaxed);
        self.replication.answers.store(0, Ordering::Relaxed);
        self.capabilities
            .store(session.capabilities.bits(), Ordering::Relaxed);
        self.outbox.open(session.id, self.shared.buffer_max());
    }
    /// Only for the task whose turn it is. Safe to call twice.
    pub fn disconnect(&self, reason: HandshakeReason) {
        let was_connected = {
            let mut report = self.report.lock();
            if report.stage == Stage::Connected {
                report.enter(Stage::Offline, reason);
            }
            report.ends = None;
            std::mem::take(&mut report.session) != 0
        };
        self.outbox.close();
        if !was_connected {
            return;
        }
        self.shared.reasons.count(reason);
        let Some(host) = self.host.upgrade() else {
            return;
        };
        // Nothing can be committed any more, so nobody marks a chart again.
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
