// SPDX-License-Identifier: GPL-3.0-or-later
//! What the agent tells Netdata Cloud about its nodes, their contexts and alerts, and how it answers queries from there.
//!
//! [`Nodes`] stands between the connection ([`nd_cloud`]) and the data of the daemon. It knows for each node what Cloud has
//! still to hear and when. One thread sends all of it; whoever changes something only leaves a mark.
//!
//! # How the daemon joins it
//!
//! 1. [`Nodes::new`], with its [`Daemon`] and the hosts of the model, of which there is none yet. It is the [`nd_cloud::Agent`], and the [`nd_health::Cloud`] of health.
//! 2. `nd_cloud::Cloud::new(config, nodes, Queries::new(site, handler))` gives the connection and the commands of Cloud.
//! 3. [`Nodes::join`] with the connection, the contexts and health, which all have the nodes already. It needs the local host,
//!    and comes before the claim is loaded.
//! 4. The hooks of the model, the functions, the contexts and the streams call the methods with the names of the events.
//!    None of them waits.
//! 5. A thread for [`Nodes::run`]. [`Nodes::stop`] ends it.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod agent;
mod alerts;
mod board;
mod commands;
mod contexts;
mod describe;
mod events;
mod line;
mod pass;
mod queries;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nd_base::Seconds;
use nd_cloud::{Cloud, Restarts};
use nd_metadata::Write;
use nd_model::{Host, Hosts, LabelSource};
use parking_lot::{Mutex, RwLock};
use tokio::sync::Notify;
use uuid::Uuid;

pub use alerts::Alerts;
pub use contexts::Contexts;
pub use queries::{Queries, Serve};

use board::Board;
use line::Line;

/// What the crate needs from the rest of the daemon. The methods must not wait, and must not call [`Nodes`] back.
pub trait Daemon: Send + Sync + 'static {
    /// This daemon can train models.
    fn ml_capable(&self) -> bool;
    /// Machine learning runs for the host, here.
    fn ml_enabled(&self, host: &Host) -> bool;
    /// The connection of the child carries functions. Asked for children that are connected.
    fn child_has_functions(&self, host: &Host) -> bool;
    /// Queues a change of the metadata database. The order counts.
    fn store(&self, write: Write);
    /// The node id of the host, or the claim of this agent, changed: a child that is connected must hear of it, and the
    /// path of the stream must go out again. Never called for this agent itself.
    fn tell_child(&self, host: &Arc<Host>);
    /// The claim of a child, if it has one of its own.
    fn child_claim_id(&self, _host: &Host) -> Option<Uuid> {
        None
    }
    /// What the parent of this agent said.
    fn parent(&self) -> nd_cloud::Parent {
        nd_cloud::Parent::default()
    }
    /// The claim was loaded again: the registry needs the address of Cloud, and the parent the claim.
    fn claiming_reloaded(&self) {}
    /// For the chart of the latency.
    fn message_acked(&self, _latency: Duration) {}
}

/// What does not change while the daemon runs.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    /// Of this agent, as `/api/v1/info` shows it.
    pub version: String,
    pub release_channel: String,
    /// `[web] custom dashboard_info.js`.
    pub custom_info: String,
    /// When the daemon started.
    pub started: Seconds,
    /// The claim that the metadata database has for this agent. The node ids of the hosts belong to it.
    pub stored_claim: Option<Uuid>,
}

/// What [`Nodes`] reports from, and what has the nodes itself. It keeps only weak references to what the daemon ends first.
pub struct Joined {
    pub cloud: Cloud,
    pub contexts: Arc<dyn Contexts>,
    /// None when health is off.
    pub alerts: Option<Arc<dyn Alerts>>,
}

/// Of [`Joined`].
struct Sources {
    contexts: Weak<dyn Contexts>,
    alerts: Option<Weak<dyn Alerts>>,
}

/// The nodes of this agent, as Cloud knows them.
///
/// Until [`Self::join`] the daemon starts, and there is no connection: events leave their marks, and nothing is sent.
pub struct Nodes {
    settings: Settings,
    daemon: Arc<dyn Daemon>,
    /// Their hooks have the nodes.
    hosts: Weak<Hosts>,
    sources: OnceLock<Sources>,
    /// The connection has this as its agent, so [`Self::run`] lets go of it at the end.
    line: RwLock<Option<Arc<dyn Line>>>,
    /// The claim that the node ids belong to.
    claim: Mutex<Option<Uuid>>,
    /// Held only for a moment, and with it no other lock is taken.
    board: Mutex<Board>,
    /// There is something to do earlier than expected.
    news: Notify,
    /// The pauses after panics of the thread.
    restarts: Mutex<Restarts>,
    has_ended: AtomicBool,
    clock: Box<dyn Fn() -> Duration + Send + Sync>,
}

impl Nodes {
    pub fn new(settings: Settings, daemon: Arc<dyn Daemon>, hosts: &Arc<Hosts>) -> Arc<Self> {
        let start = Instant::now();
        Arc::new(Self::with_clock(
            settings,
            daemon,
            hosts,
            Box::new(move || start.elapsed()),
        ))
    }

    fn with_clock(
        settings: Settings,
        daemon: Arc<dyn Daemon>,
        hosts: &Arc<Hosts>,
        clock: Box<dyn Fn() -> Duration + Send + Sync>,
    ) -> Self {
        Self {
            claim: Mutex::new(settings.stored_claim),
            settings,
            daemon,
            hosts: Arc::downgrade(hosts),
            sources: OnceLock::new(),
            line: RwLock::default(),
            board: Mutex::default(),
            news: Notify::new(),
            restarts: Mutex::new(Restarts::new(Duration::from_secs(1))),
            has_ended: AtomicBool::new(false),
            clock,
        }
    }

    /// Once, when this agent has its own host.
    pub fn join(&self, to: Joined) {
        self.join_line(Arc::new(to.cloud), &to.contexts, to.alerts.as_ref());
    }

    fn join_line(
        &self,
        line: Arc<dyn Line>,
        contexts: &Arc<dyn Contexts>,
        alerts: Option<&Arc<dyn Alerts>>,
    ) {
        // only the first call counts
        self.sources.get_or_init(|| Sources {
            contexts: Arc::downgrade(contexts),
            alerts: alerts.map(Arc::downgrade),
        });
        *self.line.write() = Some(line);
        if let Some(local) = self.hosts().and_then(|hosts| hosts.localhost()) {
            // with this source they survive a reload of the labels
            let source = LabelSource::AUTO | LabelSource::ACLK;
            local.change_labels(|labels| {
                for (name, value) in [
                    ("_aclk_available", "true"),
                    ("_mqtt_version", "5"),
                    ("_aclk_ng_new_cloud_protocol", "true"),
                ] {
                    labels.set(name, value, source);
                }
            });
            self.label_proxy(&local);
            self.start_local(&local);
        }
    }

    /// A claim can change the proxy.
    fn label_proxy(&self, local: &Arc<Host>) {
        const NAME: &str = "_aclk_proxy";
        let Some(proxy) = self.line().map(|line| line.proxy_label()) else {
            return;
        };
        if local.labels().get(NAME).is_none_or(|old| **old != *proxy) {
            let source = LabelSource::AUTO | LabelSource::ACLK;
            local.change_labels(|labels| {
                labels.set(NAME, proxy, source);
            });
        }
    }

    /// Ends [`Self::run`]. Call it before the connection to Cloud ends.
    pub fn stop(&self) {
        self.has_ended.store(true, Ordering::Release);
        self.news.notify_one();
    }

    fn has_ended(&self) -> bool {
        self.has_ended.load(Ordering::Acquire)
    }

    /// `None` when the model is gone.
    fn hosts(&self) -> Option<Arc<Hosts>> {
        self.hosts.upgrade()
    }

    fn contexts(&self) -> Option<Arc<dyn Contexts>> {
        self.sources.get()?.contexts.upgrade()
    }

    fn alerts(&self) -> Option<Arc<dyn Alerts>> {
        self.sources.get()?.alerts.as_ref()?.upgrade()
    }

    /// `None` before the nodes are joined, and after [`Self::run`].
    fn line(&self) -> Option<Arc<dyn Line>> {
        self.line.read().clone()
    }

    /// Here, but not in the database.
    fn set_node_id(&self, host: &Host, node_id: Option<Uuid>) {
        host.node_id.store(node_id.map(Arc::new));
        if let Some(contexts) = self.contexts() {
            contexts.renamed(host);
        }
    }

    fn now(&self) -> Duration {
        (self.clock)()
    }

    /// Changes the board, and wakes the thread when something is due earlier than it expects.
    fn mark(&self, change: impl FnOnce(&mut Board, Duration)) {
        let now = self.now();
        let is_earlier = {
            let mut board = self.board.lock();
            change(&mut board, now);
            board.is_due_before_wake()
        };
        if is_earlier {
            self.news.notify_one();
        }
    }
}

fn wall_clock() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}
