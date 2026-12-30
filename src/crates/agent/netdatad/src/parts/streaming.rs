// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming between children and parents, with replication: `nd-streaming`, in both directions. `nd-introspect` shows it.
//!
//! - Needs: stream.conf, `[db]` for replication, the model, functions (calls go both ways), contexts, ML, health, the
//!   metadata. [`world`] answers what `nd-streaming` asks of them.
//! - Gives: [`Streaming`] to the hooks of the model, to ML for its models, to the API and to the charts of the daemon.
//! - Runs: a host that is sent is a task of the runtime. Children have threads of their own, as many as C has, and
//!   so has the history that parents ask for.
//! - Start: [`open`] before the model, whose hooks need the sender. [`receive`] after it. Children are refused until
//!   [`start`], when all is ready that they need.
//! - Stop: [`Step::RefuseWork`] refuses children. [`Step::CollectorsStreaming`] ends first the connections to parents, before
//!   the collectors, whose charts have to stay at the parents, and last those of children. [`Step::Replication`] ends the
//!   threads of replication.
//! - Cloud gives the claim id and the state of its connection, and hears of children that come and go.

mod conf;
mod shown;
mod world;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
use nd_streaming::News;
use nd_streaming::receive::Receivers;
use nd_streaming::send::Sender;
use tokio::runtime::Handle;

use super::cloud::Cloud;
use super::contexts::Contexts;
use super::metadata::Metadata;
use super::ml::Ml;
use super::model::functions_of;
use super::storage;
use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;

/// A virtual node or a clean-up waits so long for the connection of a child to end. C has 2 seconds, which is not enough for
/// a child whose samples are being stored.
const DISCONNECT_LIMIT: Duration = Duration::from_secs(20);

/// Whom streaming works with.
pub struct Needs {
    pub settings: Arc<Settings>,
    pub functions: Arc<Functions>,
    pub health: Arc<Health>,
    pub ml: Option<Arc<Ml>>,
    pub metadata: Arc<Metadata>,
    pub storage: Arc<storage::Joined>,
    pub cloud: Cloud,
    /// Queries of users that run now. They come before replication.
    pub queries: Arc<AtomicUsize>,
    pub started: Seconds,
}

pub struct Streaming {
    needs: Needs,
    /// Known after the model is made.
    hosts: OnceLock<Arc<Hosts>>,
    /// The medians of the last starts and stops, in milliseconds.
    start_time_ms: u32,
    shutdown_time_ms: u32,
    is_parent: bool,
    /// The daemon is ready, and does not stop yet.
    accepts: AtomicBool,
    // both need this value, so they come after it
    sender: OnceLock<Arc<Sender>>,
    receivers: OnceLock<Arc<Receivers>>,
}

/// Tells the parent and Cloud when the functions of a host change. Those of the local host exist before the host does.
#[derive(Clone, Default)]
pub struct Announcer(Arc<OnceLock<(Weak<Host>, Weak<Streaming>)>>);

impl Announcer {
    pub fn connect(&self, host: &Arc<Host>, streaming: &Arc<Streaming>) {
        // there is one of each
        let _ = self
            .0
            .set((Arc::downgrade(host), Arc::downgrade(streaming)));
    }
    fn with<T>(&self, act: impl FnOnce(&Host, &Streaming) -> T) -> Option<T> {
        let (host, streaming) = self.0.get()?;
        Some(act(&*host.upgrade()?, &*streaming.upgrade()?))
    }
}

impl HostHooks for Announcer {
    fn changed(&self, manifest: bool) {
        self.with(|host, streaming| {
            if let Some(sender) = streaming.sender() {
                sender.functions_changed(host);
            }
            if manifest {
                streaming.needs.cloud.nodes.functions_changed(host);
            }
        });
    }
    fn wants_removals(&self) -> bool {
        self.with(|host, streaming| streaming.sender().is_some_and(|s| s.sending(host).1))
            .unwrap_or(false)
    }
}

/// Reads stream.conf and makes the sender. Nothing is sent before the first sample of a host.
pub fn open(parts: &mut Parts, needs: Needs) -> Arc<Streaming> {
    let settings = needs.settings.clone();
    let conf = conf::Read::new(&settings);
    conf.warn();
    let (start_time_ms, shutdown_time_ms) = needs.metadata.restart_times();
    let anomaly_charts = needs.ml.as_ref().is_some_and(|ml| ml.streams_charts());
    let ml = needs.ml.clone();
    let streaming = Arc::new(Streaming {
        needs,
        hosts: OnceLock::new(),
        start_time_ms,
        shutdown_time_ms,
        is_parent: conf.is_parent,
        accepts: AtomicBool::new(false),
        sender: OnceLock::new(),
        receivers: OnceLock::new(),
    });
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
    let sender = match Sender::new(sender_settings, streaming.clone(), Handle::current()) {
        Ok(sender) => Arc::new(sender),
        Err(e) => fatal!("Cannot start the threads of replication: {e}"),
    };
    // only here
    let _ = streaming.sender.set(sender);
    if let Some(ml) = ml {
        ml.connect(&streaming);
    }
    let stopped = streaming.clone();
    parts.on_stop_blocking(Step::Replication, "replication", move || {
        if let Some(sender) = stopped.sender() {
            sender.shutdown();
        }
    });
    streaming
}

/// Makes the side that receives. It refuses children until [`start`].
pub fn receive(streaming: &Arc<Streaming>, hosts: &Arc<Hosts>) {
    let Some(sender) = streaming.sender.get() else {
        return;
    };
    // only here
    let _ = streaming.hosts.set(hosts.clone());
    let needs = &streaming.needs;
    let conf = conf::Read::new(&needs.settings);
    let receivers = Receivers::new(
        conf.receivers(needs.storage.engine.is_some(), needs.health.settings()),
        hosts.clone(),
        sender.clone(),
        streaming.clone(),
        streaming.clone(),
    );
    match receivers {
        // only here
        Ok(receivers) => drop(streaming.receivers.set(Arc::new(receivers))),
        Err(e) => fatal!("Cannot start the threads that receive children: {e}"),
    }
}

/// Children are welcome from now on.
pub fn start(
    parts: &mut Parts,
    streaming: &Arc<Streaming>,
    hosts: &Arc<Hosts>,
    contexts: &Contexts,
) {
    let (Some(sender), Some(receivers)) = (streaming.sender.get(), streaming.receivers.get())
    else {
        return;
    };
    let ending = receivers.clone();
    parts.on_stop_blocking(Step::CollectorsStreaming, "children", move || {
        ending.shutdown();
    });
    let refusing = streaming.clone();
    parts.on_stop(Step::RefuseWork, "new children", move || async move {
        refusing.accepts.store(false, Ordering::Relaxed);
    });
    let introspection = Arc::new(Introspection {
        hosts: hosts.clone(),
        contexts: contexts.clone(),
        streams: Arc::new(nd_introspect::Streaming {
            sender: sender.clone(),
            receivers: receivers.clone(),
        }),
        facts: streaming.clone(),
    });
    if let Some(own) = hosts.localhost().and_then(|host| functions_of(&host)) {
        nd_introspect::register(&introspection, &own);
    }
    streaming.accepts.store(true, Ordering::Relaxed);
}

/// To be called after all collectors have started, so that this stops before them: what they clean up is not for the parents.
pub fn stop_first(parts: &mut Parts, streaming: &Arc<Streaming>) {
    let streaming = streaming.clone();
    parts.on_stop_blocking(Step::CollectorsStreaming, "streams to parents", move || {
        if let (Some(sender), Some(hosts)) = (streaming.sender(), streaming.hosts.get()) {
            sender.close(&hosts.all());
        }
    });
}

impl Streaming {
    pub fn sender(&self) -> Option<&Sender> {
        self.sender.get().map(|sender| &**sender)
    }
    pub fn receivers(&self) -> Option<&Receivers> {
        self.receivers.get().map(|receivers| &**receivers)
    }

    /// For the hooks: ends the connection of a child, and waits for that.
    pub fn disconnect(&self, host: &Host, reason: HandshakeReason) {
        if let Some(receivers) = self.receivers()
            && !receivers.disconnect(host, reason, DISCONNECT_LIMIT)
        {
            let name = &host.info().hostname;
            tracing::error!("STREAM RCV '{name}': the connection takes too long to end");
        }
    }

    /// Parents and children see how far back the samples of a host go.
    pub fn path_changed(&self, host: &Arc<Host>) {
        if let Some(sender) = self.sender() {
            sender.path_changed(host);
        }
        if let Some(receivers) = self.receivers() {
            receivers.tell_child(host, News::Path);
        }
    }

    /// Nobody needs the storage more than training does.
    pub fn may_train(&self) -> bool {
        self.receivers().is_none_or(|r| !r.is_backfilling())
    }

    /// Adds what streaming knows of a host.
    pub fn complete(&self, host: &Host, data: &mut HostData) {
        if let Some(sender) = self.sender() {
            (data.sending, data.is_streaming) = sender.sending(host);
        }
        if let Some(receivers) = self.receivers() {
            data.receiving = receivers.receiving(host);
        }
    }
}
