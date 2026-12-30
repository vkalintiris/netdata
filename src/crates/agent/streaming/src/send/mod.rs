// SPDX-License-Identifier: GPL-3.0-or-later
//! The side of the child.
//!
//! ```text
//! collectors ── live ──┐
//! definitions ─ chart ─┼─> outbox ──> task ──> parent
//! history ──── answer ─┘               │
//!                ^── replicate <── commands
//! ```
//!
//! [`Sender`] is one for the daemon. Its methods named like those of [`nd_model::Hooks`] are to be called from there.

mod address;
mod answer;
mod chart;
mod commands;
mod connect;
mod host;
mod live;
mod outbox;
mod parents;
mod probe;
mod replicate;
mod settings;
mod status;
mod task;
#[cfg(test)]
pub(crate) mod tests;
mod tls;
mod turns;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use nd_base::Microseconds;
use nd_model::{Chart, ChartFlags, Dimension, Host, Replicating, UpdateStream};
use nd_stream_proto::{Capabilities, handshake::HandshakeReason};
use parking_lot::Mutex;
use tokio::{runtime::Handle, sync::Semaphore};

use crate::{Environment, Link};
use chart::{ChartStream, DimensionStream, Phase};
use connect::Connector;
pub use connect::Ends;
use host::{HostStream, Session, Stage};
use live::Live;
use outbox::Traffic;
pub use parents::{Ban, ParentStatus, Rank};
use parents::{KnownParents, Waits};
use replicate::Replicator;
pub use settings::{Route, Settings};
use status::LiveCounters;
pub(crate) use status::Reasons;
pub use status::{Counters, State, Status, TrafficBytes};
use tls::Trust;

/// Hosts that look for a parent at the same time.
const CONNECTING: usize = 64;

/// Everything that all hosts share.
pub(crate) struct Shared {
    settings: Settings,
    /// For the hosts collected here.
    route: Option<Route>,
    environment: Arc<dyn Environment>,
    runtime: Handle,
    connector: Arc<Connector>,
    known_parents: KnownParents,
    counters: LiveCounters,
    connecting: Semaphore,
    replicator: Replicator,
    reasons: Reasons,
    waits: Waits,
    sessions: AtomicU64,
    runs: AtomicUsize,
    /// The daemon stops: no host starts any more.
    is_closed: AtomicBool,
}

impl Shared {
    fn next_session(&self) -> u64 {
        self.sessions.fetch_add(1, Ordering::Relaxed) + 1
    }
    fn buffer_max(&self) -> usize {
        self.settings.stream.buffer_max_size as usize
    }
    fn reconnect_delay(&self) -> u32 {
        u32::try_from(self.settings.stream.reconnect_delay_s).unwrap_or(0)
    }
    fn timeout(&self) -> Duration {
        let seconds = u64::try_from(self.settings.stream.timeout_s).unwrap_or(0);
        Duration::from_secs(seconds.max(1))
    }
}

/// Sends hosts to parents.
pub struct Sender {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.shared.replicator.stop();
    }
}

impl Sender {
    /// Starts the threads of replication. Connections begin with the first sample of a host.
    pub fn new(
        settings: Settings,
        environment: Arc<dyn Environment>,
        runtime: Handle,
    ) -> io::Result<Self> {
        let waits = Waits(Duration::from_secs(1));
        Self::with_waits(settings, environment, runtime, waits)
    }
    fn with_waits(
        settings: Settings,
        environment: Arc<dyn Environment>,
        runtime: Handle,
        waits: Waits,
    ) -> io::Result<Self> {
        let conf = &settings.stream;
        let trust = Trust {
            verify: conf.verify_certificate,
            ca_file: conf.ca_file.clone(),
            ca_path: conf.ca_path.clone(),
        };
        let threads = settings.replication_threads.max(1);
        let sender = Self {
            shared: Arc::new(Shared {
                route: Route::of(conf),
                connector: Arc::new(Connector::new(trust, conf.default_port)),
                settings,
                environment,
                runtime,
                known_parents: KnownParents::default(),
                counters: LiveCounters::default(),
                connecting: Semaphore::new(CONNECTING),
                replicator: Replicator::default(),
                reasons: Reasons::default(),
                waits,
                sessions: AtomicU64::new(0),
                runs: AtomicUsize::new(0),
                is_closed: AtomicBool::new(false),
            }),
            threads: Mutex::default(),
        };
        for number in 0..threads {
            let shared = sender.shared.clone();
            let thread = std::thread::Builder::new()
                .name(format!("REPLAY[{number}]"))
                .spawn(move || {
                    let environment = &shared.environment;
                    shared.replicator.work(|| environment.may_replicate());
                })?;
            sender.threads.lock().push(thread);
        }
        Ok(sender)
    }

    /// Sends a host that came from a child on to another parent, with the `proxy` settings for this child. Hosts collected
    /// here start by themselves. Other settings than before end the connection and begin again.
    pub fn start(&self, host: &Arc<Host>, route: Route) {
        let stream = HostStream::of_or_new(host, &self.shared);
        if let Some(run) = stream.begin(route) {
            task::spawn(stream, run);
        }
    }
    /// From now on nothing is sent, whatever still happens to the hosts. The daemon does this before its collectors end: what these
    /// clean up would hide the charts at the parent, where they have to stay until the daemon is back.
    pub fn close(&self, hosts: &[Arc<Host>]) {
        self.shared.is_closed.store(true, Ordering::Release);
        for host in hosts {
            self.stop(host, HandshakeReason::SHUTDOWN);
        }
    }
    /// After it returns nothing is sent any more. Call it when the child of a host leaves, and before a host is archived or
    /// removed: the task of a host does not end by itself while all its parents are refused. A host that is collected here starts again
    /// with its next sample.
    pub fn stop(&self, host: &Host, reason: HandshakeReason) {
        if let Some(stream) = HostStream::of(host) {
            stream.end(reason);
        }
    }
    /// The end of the daemon, after [`Self::close`]. It waits for the answers that are being made.
    pub fn shutdown(&self) {
        self.shared.replicator.stop();
        for thread in self.threads.lock().drain(..) {
            if thread.join().is_err() {
                tracing::error!("a replication thread panicked");
            }
        }
    }

    /// What this host shares with the side that receives it.
    pub fn link(&self, host: &Arc<Host>) -> Arc<Link> {
        HostStream::of_or_new(host, &self.shared).link.clone()
    }

    /// `Hooks::update_stream`.
    #[inline]
    pub fn update_stream(
        &self,
        chart: &Arc<Chart>,
        now: Microseconds,
    ) -> Option<Box<dyn UpdateStream>> {
        let shared = &self.shared;
        if shared.route.is_none() && shared.runs.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let stream = match ChartStream::of(chart) {
            Some(stream) if stream.host.is_running() => stream,
            _ => self.first_update(chart)?,
        };
        let session = stream.host.session()?;
        Some(Box::new(Live::new(stream, session, now)))
    }
    #[cold]
    fn first_update(&self, chart: &Arc<Chart>) -> Option<Arc<ChartStream>> {
        let host = chart.host.upgrade()?;
        let is_running = HostStream::of(&host).is_some_and(|stream| stream.is_running());
        if !is_running {
            let route = self.shared.route.as_ref()?;
            if !host.is_localhost && !host.is_virtual() {
                return None;
            }
            self.start(&host, route.clone());
        }
        let stream = HostStream::of_or_new(&host, &self.shared);
        Some(ChartStream::of_or_new(chart, &stream))
    }

    /// `Hooks::chart_changed`. Only the end of a chart is told now; all else waits for its next sample.
    pub fn chart_changed(&self, chart: &Arc<Chart>) {
        if !chart.flags().contains(ChartFlags::OBSOLETE) {
            return;
        }
        let Some(host) = chart.host.upgrade() else {
            return;
        };
        if let Some(stream) = HostStream::of(&host)
            && let Some(session) = stream.session()
        {
            ChartStream::of_or_new(chart, &stream).define(chart, &session);
        }
    }
    /// `Hooks::chart_removed`.
    pub fn chart_removed(&self, chart: &Chart) {
        if let Some(stream) = ChartStream::of(chart) {
            stream.forget(chart);
        }
    }

    /// `Hooks::host_changed`: its labels may be new.
    pub fn host_changed(&self, host: &Host) {
        with_session(host, |stream, session| stream.send_labels(host, session));
    }
    /// `Hooks::host_variable_changed`.
    pub fn host_variable_changed(&self, host: &Host, name: &str, value: f64) {
        with_session(host, |stream, session| {
            stream.send_variable(name, value, session);
        });
    }
    /// `HostHooks::changed` of the functions of the host.
    pub fn functions_changed(&self, host: &Host) {
        with_session(host, |stream, session| stream.send_functions(host, session));
    }
    /// The agent that collects the host was claimed, or got another claim id.
    pub fn claim_changed(&self, host: &Host) {
        with_session(host, |stream, session| {
            stream.send_claim(host, session);
            stream.send_path(host, session);
        });
    }
    /// The path of the host changed, by its child, its node id or its retention.
    pub fn path_changed(&self, host: &Host) {
        with_session(host, |stream, session| stream.send_path(host, session));
    }

    /// Sends a trained model, complete with its first and last line. False when the parent does not take it now: it does
    /// not know the dimension yet, or not models.
    pub fn send_model(&self, chart: &Chart, dimension: &Dimension, message: &[u8]) -> bool {
        let Some(stream) = ChartStream::of(chart) else {
            return false;
        };
        let Some(session) = stream.host.session() else {
            return false;
        };
        let is_wanted = stream
            .known(session.id)
            .is_some_and(|known| known.phase != Phase::Ignored);
        let outbox = &stream.host.outbox;
        is_wanted
            && session.has(Capabilities::ML_MODELS)
            && DimensionStream::slot(dimension, session.id).is_some()
            && outbox
                .commit(session.id, Traffic::Metadata, message)
                .is_ok()
    }

    /// For `HostData`: the charts that replicate, and whether a parent is connected.
    pub fn sending(&self, host: &Host) -> (Replicating, bool) {
        HostStream::of(host).map_or_else(Default::default, |stream| {
            (stream.replication.progress(), stream.session().is_some())
        })
    }
    /// None for a host that never was sent.
    pub fn status(&self, host: &Host) -> Option<Status> {
        let stream = HostStream::of(host)?;
        let report = stream.report.lock().clone();
        let replicating = stream.replication.progress();
        let state = match report.stage {
            Stage::Off => State::Disabled,
            Stage::Offline => State::Offline,
            Stage::Pending => State::Pending,
            Stage::Connecting => State::Connecting,
            Stage::NoDestination => State::NoDestination,
            Stage::Failed => State::Failed,
            Stage::Connected if replicating.started == 0 => State::Waiting,
            Stage::Connected if replicating.now > 0 => State::Replicating,
            Stage::Connected => State::Running,
        };
        // of the connection there is; without one there is nothing
        let [data, metadata, functions, replication] = if state.is_connected() {
            stream
                .traffic
                .each_ref()
                .map(|bytes| bytes.load(Ordering::Relaxed))
        } else {
            [0; 4]
        };
        let session = stream.session();
        let parents = stream.run().map_or(report.stopped_parents, |run| {
            run.parents.lock().status(&self.shared.known_parents)
        });
        Some(Status {
            state,
            since: report.since,
            reason: report.reason,
            connections: report.connections,
            hops: report.hops,
            ends: report.ends,
            destination: report.destination,
            tls: report.tls,
            capabilities: session.map_or(Capabilities::empty(), |session| session.capabilities),
            replicating,
            traffic: TrafficBytes {
                data,
                metadata,
                functions,
                replication,
            },
            received: stream.received.load(Ordering::Relaxed),
            parents,
            buffer: (stream.outbox.used(), stream.outbox.max()),
        })
    }
    /// What all hosts did together.
    pub fn counters(&self) -> Counters {
        self.shared.counters.now()
    }
    /// How often a parent gave no useful answer to `/api/v3/stream_info`, or one that says that it does not take the host
    /// now, by reason.
    pub fn info_failures(&self) -> Vec<(HandshakeReason, u64)> {
        self.shared.counters.info_failures()
    }
    /// How often attempts and connections ended since the start, by reason.
    pub fn endings(&self) -> Vec<(HandshakeReason, u64)> {
        self.shared.reasons.all()
    }
}

fn with_session(host: &Host, act: impl FnOnce(&HostStream, Session)) {
    if let Some(stream) = HostStream::of(host)
        && let Some(session) = stream.session()
    {
        act(&stream, session);
    }
}
