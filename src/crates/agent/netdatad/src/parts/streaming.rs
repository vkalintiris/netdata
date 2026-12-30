// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming between children and parents, with replication: `nd-streaming`, in both directions. `nd-introspect` shows it.
//!
//! - Needs: stream.conf, `[db]` for replication, the model, functions (calls go both ways), contexts, ML, health, the
//!   metadata. [`for_streaming`] answers what `nd-streaming` asks of them.
//! - Gives: [`Sending`] to ML for its models, and to contexts. [`Streaming`], which has it, to the hooks of the model, to the
//!   API and to the charts of the daemon.
//! - Runs: a host that is sent is a task of the runtime. Children have threads of their own, as many as C has, and
//!   so has the history that parents ask for.
//! - Start: [`open`], then [`receive`], both before the first host, as the hooks of the model need them. Children are refused
//!   until [`start`], when all is ready that they need.
//! - Stop: [`Step::RefuseWork`] refuses children. [`Step::CollectorsStreaming`] ends first the connections to parents, before
//!   the collectors, whose charts have to stay at the parents, and last those of children. [`Step::Replication`] ends the
//!   threads of replication.
//! - Cloud gives the claim id and the state of its connection, and hears of children that come and go.

mod conf;
mod for_streaming;
mod views;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use nd_base::Seconds;
use nd_functions::{Functions, HostHooks};
use nd_health::Health;
use nd_introspect::Introspection;
use nd_log::fatal;
use nd_model::{Host, HostData, Hosts};
use nd_stream_proto::compression::CompressionLevels;
use nd_stream_proto::handshake::HandshakeReason;
use nd_streaming::receive::Receivers;
use nd_streaming::send::Sender;
use nd_streaming::{Environment, News};
use tokio::runtime::Handle;

use self::for_streaming::{ForReceivers, ForStreaming};
use super::cloud::CloudHandles;
use super::metadata::Metadata;
use super::ml::Ml;
use super::model::functions_of;
use super::storage;
use crate::boot::Agent;
use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;

/// A virtual node or a clean-up waits so long for the connection of a child to end. C has 2 seconds, which is not enough for
/// a child whose samples are being stored.
const DISCONNECT_LIMIT: Duration = Duration::from_secs(20);

/// Whom streaming works with, in both directions. Streaming is made before there is an [`Agent`].
pub struct Needs {
    pub settings: Arc<Settings>,
    pub functions: Arc<Functions>,
    pub health: Arc<Health>,
    pub metadata: Arc<Metadata>,
    pub cloud: CloudHandles,
    /// Queries of users that run now. They come before replication.
    pub queries: Arc<AtomicUsize>,
    pub started: Seconds,
    /// The charts of machine learning go to the parent too.
    pub anomaly_charts: bool,
}

/// The side that sends. It needs no hosts, so it is there for the engines that are made before the other side.
#[derive(Clone)]
pub struct Sending {
    for_streaming: Arc<ForStreaming>,
    sender: Arc<Sender>,
}

/// Both sides.
pub struct Streaming {
    sending: Sending,
    receivers: Arc<Receivers>,
    hosts: Arc<Hosts>,
    is_parent: bool,
    is_child: bool,
}

/// Tells the parent and Cloud when the functions of a host change.
pub struct Announcer {
    host: Weak<Host>,
    streaming: Weak<Streaming>,
}

impl Announcer {
    pub fn new(host: &Arc<Host>, streaming: &Arc<Streaming>) -> Self {
        Self {
            host: Arc::downgrade(host),
            streaming: Arc::downgrade(streaming),
        }
    }
}

impl HostHooks for Announcer {
    fn changed(&self, manifest: bool) {
        let (Some(host), Some(streaming)) = (self.host.upgrade(), self.streaming.upgrade()) else {
            return;
        };
        streaming.sender().functions_changed(&host);
        if manifest {
            streaming
                .sending
                .for_streaming
                .cloud
                .nodes
                .functions_changed(&host);
        }
    }
    fn wants_removals(&self) -> bool {
        let there = self.host.upgrade().zip(self.streaming.upgrade());
        there.is_some_and(|(host, streaming)| streaming.sender().sending(&host).1)
    }
}

/// The same for the local host, whose functions exist before it. Until [`Self::connect`] nobody has heard of the host, so there
/// is nobody to tell.
#[derive(Clone, Default)]
pub struct LocalAnnouncer(Arc<OnceLock<Announcer>>);

impl LocalAnnouncer {
    pub fn connect(&self, host: &Arc<Host>, streaming: &Arc<Streaming>) {
        // there is one of each
        let _ = self.0.set(Announcer::new(host, streaming));
    }
}

impl HostHooks for LocalAnnouncer {
    fn changed(&self, manifest: bool) {
        if let Some(announcer) = self.0.get() {
            announcer.changed(manifest);
        }
    }
    fn wants_removals(&self) -> bool {
        self.0.get().is_some_and(HostHooks::wants_removals)
    }
}

/// Reads stream.conf and makes the sender. Nothing is sent before the first sample of a host.
pub fn open(parts: &mut Parts, needs: Needs) -> Sending {
    let settings = needs.settings.clone();
    let conf = conf::Read::new(&settings);
    conf.warn();
    let anomaly_charts = needs.anomaly_charts;
    let for_streaming = Arc::new(ForStreaming::new(needs));
    let sender_settings = conf.sender(anomaly_charts);
    let usual = if settings.defaults.fast_compression {
        CompressionLevels::FASTEST
    } else {
        CompressionLevels::default()
    };
    // the usual value may be there because a whole configuration was copied
    if sender_settings.stream.compression_levels.lz4 != usual.lz4 {
        tracing::warn!(
            "STREAM [send]: \"lz4 compression acceleration\" has no effect, as LZ4 has one speed here."
        );
    }
    let sender = match Sender::new(sender_settings, for_streaming.clone(), Handle::current()) {
        Ok(sender) => Arc::new(sender),
        Err(e) => fatal!("Cannot start the threads of replication: {e}"),
    };
    let stopped = sender.clone();
    parts.on_stop_blocking(Step::Replication, "replication", move || {
        stopped.shutdown();
    });
    Sending {
        for_streaming,
        sender,
    }
}

/// Makes the side that receives. It refuses children until [`start`].
pub fn receive(
    settings: &Settings,
    sending: Sending,
    hosts: &Arc<Hosts>,
    storage: &Arc<storage::Storage>,
    ml: Option<&Arc<Ml>>,
) -> Arc<Streaming> {
    let for_streaming = &sending.for_streaming;
    let conf = conf::Read::new(settings);
    let for_receivers = ForReceivers {
        for_streaming: for_streaming.clone(),
        storage: storage.clone(),
        ml: ml.cloned(),
    };
    let receivers = Receivers::new(
        conf.receivers(storage.engine.is_some(), for_streaming.health.settings()),
        hosts.clone(),
        sending.sender.clone(),
        for_streaming.clone(),
        Arc::new(for_receivers),
    );
    let receivers = match receivers {
        Ok(receivers) => Arc::new(receivers),
        Err(e) => fatal!("Cannot start the threads that receive children: {e}"),
    };
    for_streaming.connect(&receivers);
    Arc::new(Streaming {
        is_parent: conf.is_parent,
        is_child: settings.facts.stream_child,
        sending,
        receivers,
        hosts: hosts.clone(),
    })
}

/// Children are welcome from now on.
pub fn start(parts: &mut Parts, agent: &Agent) {
    let streaming = &agent.streaming;
    let Streaming {
        sending: Sending {
            for_streaming,
            sender,
        },
        receivers,
        hosts,
        ..
    } = &**streaming;
    let ending = receivers.clone();
    parts.on_stop_blocking(Step::CollectorsStreaming, "children", move || {
        ending.shutdown();
    });
    let refusing = for_streaming.clone();
    parts.on_stop(Step::RefuseWork, "new children", move || async move {
        refusing.accepts.store(false, Ordering::Relaxed);
    });
    let introspection = Arc::new(Introspection {
        hosts: hosts.clone(),
        contexts: agent.contexts.clone(),
        streams: Arc::new(nd_introspect::Streaming {
            sender: sender.clone(),
            receivers: receivers.clone(),
        }),
        facts: streaming.clone(),
    });
    if let Some(own) = hosts.localhost().and_then(|host| functions_of(&host)) {
        nd_introspect::register(&introspection, &own);
    }
    for_streaming.accepts.store(true, Ordering::Relaxed);
}

/// To be called after all collectors have started, so that this stops before them: what they clean up is not for the parents.
pub fn stop_first(parts: &mut Parts, agent: &Agent) {
    let streaming = agent.streaming.clone();
    parts.on_stop_blocking(Step::CollectorsStreaming, "streams to parents", move || {
        streaming.sender().close(&streaming.hosts.all());
    });
}

impl Sending {
    pub fn sender(&self) -> &Sender {
        &self.sender
    }

    /// Parents and children see how far back the samples of a host go.
    pub fn path_changed(&self, host: &Arc<Host>) {
        self.sender.path_changed(host);
        self.for_streaming.tell_child(host, News::Path);
    }

    /// Nobody needs the storage more than training does.
    pub fn may_train(&self) -> bool {
        !self.for_streaming.is_backfilling()
    }
}

impl Streaming {
    pub fn sender(&self) -> &Sender {
        &self.sending.sender
    }
    pub fn receivers(&self) -> &Receivers {
        &self.receivers
    }

    /// The daemon is ready for children, and does not stop yet.
    pub fn is_open(&self) -> bool {
        self.sending.for_streaming.accepts.load(Ordering::Relaxed)
    }

    /// For the hooks: ends the connection of a child, and waits for that.
    pub fn disconnect(&self, host: &Host, reason: HandshakeReason) {
        if !self.receivers.disconnect(host, reason, DISCONNECT_LIMIT) {
            let name = &host.info().hostname;
            tracing::error!("STREAM RCV '{name}': the connection takes too long to end");
        }
    }

    /// Adds what streaming knows of a host.
    pub fn complete(&self, host: &Host, data: &mut HostData) {
        (data.sending, data.is_streaming) = self.sender().sending(host);
        data.receiving = self.receivers.receiving(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dynamic configuration registers its function before there is a local host.
    #[test]
    fn functions_without_a_host_are_told_to_nobody() {
        let announcer = LocalAnnouncer::default();
        announcer.changed(true);
        assert!(!announcer.wants_removals());
    }
}
