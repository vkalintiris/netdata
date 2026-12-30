// SPDX-License-Identifier: GPL-3.0-or-later
//! One connection of a child, as others see it, and what a host remembers of its connections.

use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use nd_base::Seconds;
use nd_functions::Link as FunctionLink;
use nd_ingest::Refused as RefusedSamples;
use nd_model::{Host, Replicating, SlotId};
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use parking_lot::{Condvar, Mutex};
use tokio_util::sync::CancellationToken;

use super::outbox::{Outbox, Refused};
use crate::send::Ends;

/// Charts whose history is on its way, and what went over the connection for that.
#[derive(Default)]
pub(super) struct Replication {
    now: AtomicU32,
    started: AtomicU32,
    pub requests: AtomicU64,
    pub answers: AtomicU64,
}

/// Only the connection changes these.
impl Replication {
    pub fn begin(&self) {
        if self.now.load(Relaxed) == 0 {
            self.started.store(0, Relaxed);
        }
        self.started.fetch_add(1, Relaxed);
        self.now.fetch_add(1, Relaxed);
    }
    pub fn finish(&self) {
        let now = self.now.load(Relaxed);
        self.now.store(now.saturating_sub(1), Relaxed);
    }
    /// Charts can go while they replicate, so the count is corrected now and then.
    pub fn correct(&self, now: u32) {
        self.now.store(now, Relaxed);
    }
    pub fn is_running(&self) -> bool {
        self.now.load(Relaxed) > 0
    }
    pub fn progress(&self) -> Replicating {
        Replicating {
            now: self.now.load(Relaxed),
            started: self.started.load(Relaxed),
        }
    }
}

pub(super) struct Live {
    /// That of [`nd_model::HostPin::attach`].
    pub attachment: u32,
    pub capabilities: Capabilities,
    pub since: Seconds,
    pub peer: String,
    pub tls: bool,
    pub ends: OnceLock<Ends>,
    pub outbox: Outbox,
    pub replication: Replication,
    /// As the session of the connection last counted them.
    pub refused: Mutex<RefusedSamples>,
    /// The child had to wait for its turn, and that is over.
    pub has_started: AtomicBool,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    started: Instant,
    /// Milliseconds after `started`.
    last_traffic: AtomicU64,
    pub stop: CancellationToken,
    reason: AtomicI32,
    is_gone: Mutex<bool>,
    gone: Condvar,
}

impl Live {
    pub fn new(
        attachment: u32,
        capabilities: Capabilities,
        since: Seconds,
        peer: String,
        tls: bool,
    ) -> Self {
        Self {
            attachment,
            capabilities,
            since,
            peer,
            tls,
            ends: OnceLock::new(),
            outbox: Outbox::default(),
            replication: Replication::default(),
            refused: Mutex::default(),
            has_started: AtomicBool::new(false),
            bytes_in: AtomicU64::new(0),
            bytes_out: AtomicU64::new(0),
            started: Instant::now(),
            last_traffic: AtomicU64::new(0),
            stop: CancellationToken::new(),
            reason: AtomicI32::new(HandshakeReason::NEVER.0),
            is_gone: Mutex::new(false),
            gone: Condvar::new(),
        }
    }
    pub fn has(&self, capability: Capabilities) -> bool {
        self.capabilities.contains(capability)
    }
    pub fn touch(&self) {
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_traffic.store(now, Relaxed);
    }
    pub fn idle(&self) -> Duration {
        let last = Duration::from_millis(self.last_traffic.load(Relaxed));
        self.started.elapsed().saturating_sub(last)
    }

    /// Ends the connection. The first reason counts.
    pub fn end(&self, reason: HandshakeReason) {
        let never = HandshakeReason::NEVER.0;
        let _ = self
            .reason
            .compare_exchange(never, reason.0, Relaxed, Relaxed);
        self.stop.cancel();
    }
    pub fn reason(&self) -> HandshakeReason {
        HandshakeReason(self.reason.load(Relaxed))
    }
    pub fn set_gone(&self) {
        *self.is_gone.lock() = true;
        self.gone.notify_all();
    }
    /// True when the end of the connection is complete before the time is over.
    pub fn wait_until_gone(&self, limit: Duration) -> bool {
        let mut is_gone = self.is_gone.lock();
        self.gone
            .wait_while_for(&mut is_gone, |is_gone| !*is_gone, limit);
        *is_gone
    }

    /// Queues whole messages. A child that does not read them is disconnected.
    pub fn send(&self, messages: &[u8]) -> bool {
        let sent = self.outbox.push(messages);
        if sent == Err(Refused::Full) {
            self.end(HandshakeReason::BUFFER_OVERFLOW);
        }
        sent.is_ok()
    }
}

/// The way of function calls to the child.
pub(super) struct ChildLink(pub Arc<Live>);

impl FunctionLink for ChildLink {
    fn send(&self, message: Vec<u8>) -> bool {
        self.0.send(&message)
    }
    fn supports_progress(&self) -> bool {
        self.0.has(Capabilities::PROGRESS)
    }
}

/// What a host keeps when its child goes.
#[derive(Default)]
pub(super) struct Received {
    /// Whoever attaches a child or ends its connection, so that the daemon hears of one after the other.
    pub turn: Mutex<()>,
    pub current: Mutex<Option<Arc<Live>>>,
    /// Paths and identities are rendered and queued with it, so that the child gets the newest one last.
    pub order: Mutex<()>,
    /// Why the last connection ended.
    pub reason: AtomicI32,
    /// Of connections that ended.
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    pub refused: Mutex<RefusedSamples>,
}

impl Received {
    pub fn of(host: &Host) -> Option<Arc<Self>> {
        host.slots.get(SlotId::StreamReceiver)
    }
    pub fn of_or_new(host: &Host) -> Arc<Self> {
        host.slots.get_or_init(SlotId::StreamReceiver, Arc::default)
    }
    pub fn live(&self) -> Option<Arc<Live>> {
        self.current.lock().clone()
    }
}

/// The connection of a host that is received now.
pub(super) fn live(host: &Host) -> Option<Arc<Live>> {
    Received::of(host)?.live()
}
