// SPDX-License-Identifier: GPL-3.0-or-later
//! The side of the parent.
//!
//! ```text
//! web server ─> accept ─> task ─> lines ─> nd-ingest ─> model
//!                           ^                 │ requests for history
//!     functions, path ──> outbox <────────────┘
//! ```
//!
//! [`Receivers`] is one for the daemon. A child has one task, and all tasks share a few threads. The task owns the hold on
//! the host, and the end of that is the one end of a connection, whatever its reason is.
//!
//! All children are read as they come, also the hundreds that come back when a parent restarts. The C daemon lets one
//! child start every 100 ms in each thread, while it is not busy. Without such a pace all are back 5 to 20 times sooner,
//! and the highest use of memory is up to a quarter above that of C (decision 41, measured with up to 500 children).
//! What bounds the work: the few threads that read; a task reads on only when it has stored what it read, so the rest waits
//! in the socket; and the limit of what waits for a child in its outbox. Who wants a pace sets `[web] accept a streaming
//! request every` in `netdata.conf`.

mod accept;
mod backfill;
mod connection;
mod daemon;
mod live;
mod outbox;
mod outward;
mod settings;
mod socket;
mod status;
#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use nd_base::Seconds;
use nd_http::{Request, StreamReply};
use nd_model::{Host, Hosts, Replicating, collect::Now};
use nd_plugin_proto::{command::JsonKind, write};
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use parking_lot::Mutex;
use tokio::runtime::{Handle, Runtime};

use crate::{
    Environment, News,
    send::{Reasons, Sender},
};
use backfill::RunningBackfills;
pub use daemon::{Daemon, Departure, Health};
use live::{Live, Received, live};
pub use settings::Settings;
use settings::Times;
pub use status::{Connected, Status};

/// How long the end of the daemon waits for its connections.
const SHUTDOWN: Duration = Duration::from_secs(5);

fn wall_seconds() -> Seconds {
    Seconds::try_from(Now::read().wall / 1_000_000).unwrap_or(Seconds::MAX)
}

/// Everything that all children share.
struct Shared {
    settings: Settings,
    times: Times,
    hosts: Arc<Hosts>,
    sender: Arc<Sender>,
    environment: Arc<dyn Environment>,
    daemon: Arc<dyn Daemon>,
    runtime: Handle,
    backfill: RunningBackfills,
    /// By address, because an attachment is unique only for its host.
    connections: Mutex<HashMap<usize, Arc<Live>>>,
    last_accepted: Mutex<Option<Instant>>,
    reasons: Reasons,
    requests: AtomicU64,
    is_stopping: AtomicBool,
}

impl Shared {
    fn is_stopping(&self) -> bool {
        self.is_stopping.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn add(&self, live: &Arc<Live>) {
        let key = Arc::as_ptr(live) as usize;
        self.connections.lock().insert(key, live.clone());
    }
    fn remove(&self, live: &Arc<Live>) {
        let key = Arc::as_ptr(live) as usize;
        self.connections.lock().remove(&key);
    }
    /// A daemon with children says so in its labels.
    fn count_children(&self) {
        if let Some(us) = self.hosts.localhost() {
            us.set_is_parent(!self.connections.lock().is_empty());
        }
    }

    /// The child learns which agents are around it.
    fn send_path(&self, host: &Arc<Host>) {
        let Some(received) = Received::of(host) else {
            return;
        };
        let _order = received.order.lock();
        let Some(live) = received.live() else {
            return;
        };
        if !live.has(Capabilities::PATHS) {
            return;
        }
        let environment = &self.environment;
        let json = self.sender.link(host).path_json(
            host,
            &environment.agent(),
            environment.features(host),
            wall_seconds(),
        );
        let mut out = Vec::new();
        write::json(&mut out, JsonKind::StreamPath, json.as_bytes());
        live.send(&out);
    }

    /// The child learns the node id that Cloud gave it, when it has one.
    fn send_node_id(&self, host: &Arc<Host>) {
        self.send_identity(host, false);
    }

    /// As [`Shared::send_node_id`], for a child that may know a claim which is no more. `has_changed`: it is told so.
    fn send_identity(&self, host: &Arc<Host>, has_changed: bool) {
        let Some(received) = Received::of(host) else {
            return;
        };
        let _order = received.order.lock();
        let Some(live) = received
            .live()
            .filter(|live| live.has(Capabilities::NODE_ID))
        else {
            return;
        };
        let node_id = host.node_id.load_full().map(|id| *id).unwrap_or_default();
        let agent = self.environment.agent();
        let claim_id = agent
            .claim_id
            .filter(|_| agent.is_cloud_online)
            // the first agent on the way up that is connected gives the claim id to all before it
            .or_else(|| self.sender.link(host).claim_of_parent())
            .unwrap_or_default();
        // a nil claim id says that there is none any more; C children ignore it
        let is_unclaimed = has_changed && agent.claim_id.is_none() && claim_id.is_nil();
        if node_id.is_nil() && !is_unclaimed {
            return;
        }
        let mut out = Vec::new();
        write::node_id(
            &mut out,
            &claim_id.to_string(),
            &node_id.to_string(),
            &self.daemon.cloud_url(),
        );
        live.send(&out);
    }
}

/// Receives the hosts of children.
pub struct Receivers {
    shared: Arc<Shared>,
    /// Of its own, because its tasks store samples and so may hold a thread for a while.
    runtime: Mutex<Option<Runtime>>,
}

impl Receivers {
    /// `sender` passes hosts on whose section has the `proxy` options.
    pub fn new(
        settings: Settings,
        hosts: Arc<Hosts>,
        sender: Arc<Sender>,
        environment: Arc<dyn Environment>,
        daemon: Arc<dyn Daemon>,
    ) -> io::Result<Self> {
        Self::with_times(
            settings,
            Times::default(),
            hosts,
            sender,
            environment,
            daemon,
        )
    }
    fn with_times(
        settings: Settings,
        times: Times,
        hosts: Arc<Hosts>,
        sender: Arc<Sender>,
        environment: Arc<dyn Environment>,
        daemon: Arc<dyn Daemon>,
    ) -> io::Result<Self> {
        let threads = settings.threads.max(1);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(threads)
            .thread_name("STREAM")
            .enable_all()
            .build()?;
        Ok(Self {
            shared: Arc::new(Shared {
                settings,
                times,
                hosts,
                sender,
                environment,
                daemon,
                runtime: runtime.handle().clone(),
                backfill: RunningBackfills::default(),
                connections: Mutex::default(),
                last_accepted: Mutex::default(),
                reasons: Reasons::default(),
                requests: AtomicU64::new(0),
                is_stopping: AtomicBool::new(false),
            }),
            runtime: Mutex::new(Some(runtime)),
        })
    }

    /// For [`nd_http::Handler::stream`]. It may wait for some seconds.
    pub fn accept(&self, request: &Request) -> StreamReply {
        accept::accept(&self.shared, request)
    }

    /// For [`Environment::tell_child`], and when Cloud gives a host its node id or its retention changes. It does not wait.
    pub fn tell_child(&self, host: &Arc<Host>, news: News) {
        match news {
            News::Path => self.shared.send_path(host),
            News::NodeId => self.shared.send_identity(host, true),
        }
    }

    /// For [`nd_model::Hooks::disconnect_child`], with [`HandshakeReason::LOCAL_VNODE_CLAIMED`]. False when the child is
    /// not gone before the time is over.
    pub fn disconnect(&self, host: &Host, reason: HandshakeReason, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        let live = {
            // a child that attaches now has the host before anybody can see its connection
            let received = Received::of_or_new(host);
            let Some(_turn) = received.turn.try_lock_until(until) else {
                return false;
            };
            received.live()
        };
        let Some(live) = live else {
            return true;
        };
        live.end(reason);
        live.wait_until_gone(until.saturating_duration_since(Instant::now()))
    }

    /// Children that are connected now.
    pub fn connected(&self) -> usize {
        self.shared.connections.lock().len()
    }
    /// What a child is told that looks for a parent. It comes later when this is false.
    pub fn accepts_children(&self) -> bool {
        !self.shared.is_stopping()
            && self.shared.daemon.accepts_children()
            && !self.shared.backfill.is_running()
    }
    /// The higher tiers of some chart are being computed. Replication, health and machine learning wait meanwhile.
    pub fn is_backfilling(&self) -> bool {
        self.shared.backfill.is_running()
    }
    /// For [`nd_model::HostData`].
    pub fn receiving(&self, host: &Host) -> Replicating {
        live(host).map_or_else(Default::default, |live| live.replication.progress())
    }
    /// None for a host that no child ever sent to this daemon since it started.
    pub fn status(&self, host: &Host) -> Option<Status> {
        let received = Received::of(host)?;
        // with the lock, so that a connection that ends is not counted twice
        let current = received.current.lock();
        let live = current.as_ref();
        let bytes = |of_live: fn(&Live) -> &AtomicU64| live.map_or(0, |l| of_live(l).load(Relaxed));
        let mut refused = *received.refused.lock();
        refused += live.map_or_else(Default::default, |live| *live.refused.lock());
        Some(Status {
            reason: match live {
                // C has the capabilities there; anything above zero reads as "CONNECTED"
                Some(live) => HandshakeReason(live.capabilities.bits().cast_signed().max(1)),
                None => HandshakeReason(received.reason.load(Relaxed)),
            },
            bytes_in: received.bytes_in.load(Relaxed) + bytes(|live| &live.bytes_in),
            bytes_out: received.bytes_out.load(Relaxed) + bytes(|live| &live.bytes_out),
            refused,
            connection: live.map(|live| Connected {
                since: live.since,
                ends: live.ends.get().copied(),
                tls: live.tls,
                capabilities: live.capabilities,
                replicating: live.replication.progress(),
                replication_requests: live.replication.requests.load(Relaxed),
                replication_answers: live.replication.answers.load(Relaxed),
            }),
        })
    }
    /// How often children asked to stream, and how often they were refused or disconnected, by reason.
    pub fn endings(&self) -> (u64, Vec<(HandshakeReason, u64)>) {
        (
            self.shared.requests.load(Relaxed),
            self.shared.reasons.all(),
        )
    }

    /// Disconnects all children. Call it before the sender ends and before the storage closes, and not on a thread of an
    /// async runtime.
    pub fn shutdown(&self) {
        self.shared
            .is_stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let all: Vec<_> = self.shared.connections.lock().values().cloned().collect();
        for live in &all {
            live.end(HandshakeReason::SHUTDOWN);
        }
        let until = Instant::now() + SHUTDOWN;
        let left = all
            .iter()
            .filter(|live| !live.wait_until_gone(until.saturating_duration_since(Instant::now())))
            .count();
        if left > 0 {
            tracing::error!("{left} connections of children did not end in time");
        }
        if let Some(runtime) = self.runtime.lock().take() {
            runtime.shutdown_timeout(until.saturating_duration_since(Instant::now()));
        }
    }
}

impl Drop for Receivers {
    fn drop(&mut self) {
        // for a daemon that did not call `shutdown`; this must not wait
        if let Some(runtime) = self.runtime.lock().take() {
            runtime.shutdown_background();
        }
    }
}
