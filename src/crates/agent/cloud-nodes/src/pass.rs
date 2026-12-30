// SPDX-License-Identifier: GPL-3.0-or-later
//! The thread that tells Cloud what the marks say.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_base::Seconds;
use nd_cloud::{Commands, Inbound, Outbound, SendError};
use nd_model::{Host, HostFlags, HostStatus, IngestStatus};
use tokio::runtime::Handle;

use crate::board::{Farewell, SETTLE, SOON, What};
use crate::{Nodes, describe, wall_clock};

/// Cloud hears that a node is online when it has data and its replication is over.
const LOOK_WHILE_NOT_READY: Duration = Duration::from_secs(5);
const STATE_AFTER_INFO: Duration = Duration::from_secs(10);
/// Cloud asks for the nodes itself when it is well. If it does not, they are introduced.
const INTRODUCE_UNASKED: Duration = Duration::from_secs(10);
const AFTER_PING_TIMEOUT: Duration = Duration::from_millis(10);
/// So long after a child left, the labels that it changed last still go out.
const LABELS_AFTER_LEAVING: Seconds = 300;

/// How long to wait for the id of a node before it is asked for again.
pub(crate) fn pause_after(times_asked: u32) -> Duration {
    const MOST: u64 = 3600;
    Duration::from_secs(match times_asked {
        0 | 1 => 10,
        more => (60 << (more - 2).min(6)).min(MOST),
    })
}

enum Wakeup {
    Command(Inbound),
    Look,
    /// The connection to Cloud was dropped by the daemon.
    End,
}

impl Nodes {
    /// Tells Cloud what is new, and does what it asks, until [`Self::stop`]. It needs a thread, but not much of its time.
    /// `runtime` must have a timer.
    pub fn run(&self, runtime: &Handle, mut commands: Commands) {
        while !self.has_ended() {
            let turn = AssertUnwindSafe(|| self.turn(runtime, &mut commands));
            match catch_unwind(turn) {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => {
                    let pause = self.restarts.lock().pause();
                    tracing::error!(
                        "ACLK: the thread of the nodes panicked, it goes on in {pause:?}"
                    );
                    let since = Instant::now();
                    while !self.has_ended() && since.elapsed() < pause {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        }
        // the connection has us, and we have it
        *self.line.write() = None;
    }

    /// Looks, waits for the next thing to do, and does it. False at the end.
    fn turn(&self, runtime: &Handle, commands: &mut Commands) -> bool {
        let wake = self.look();
        let sleep = wake.map(|at| at.saturating_sub(self.now()));
        let next = runtime.block_on(async {
            tokio::select! {
                biased;
                command = commands.recv() => command.map_or(Wakeup::End, Wakeup::Command),
                () = self.news.notified() => Wakeup::Look,
                () = until(sleep) => Wakeup::Look,
            }
        });
        match next {
            Wakeup::Command(command) => self.obey(command),
            Wakeup::Look => {}
            Wakeup::End => return false,
        }
        true
    }

    /// Sends what is due. Returns when to look again.
    pub(crate) fn look(&self) -> Option<Duration> {
        self.follow_link();
        let now = self.now();
        let next = self.board.lock().plan();
        if next.is_none_or(|at| at > now) {
            return self.with_link_poll(next);
        }
        self.pass(now);
        let next = self.board.lock().plan();
        self.with_link_poll(next)
    }

    /// The connection wakes nobody here, so its state is looked at each second.
    fn with_link_poll(&self, next: Option<Duration>) -> Option<Duration> {
        let poll = self.now() + SOON;
        Some(next.map_or(poll, |at| at.min(poll)))
    }

    /// A new connection has none of the subscriptions of the one before.
    pub(crate) fn follow_link(&self) {
        let Some(line) = self.line() else {
            return;
        };
        let link = line.link();
        let takes_data = link.online && line.takes_data();
        let is_new = {
            let mut board = self.board.lock();
            let is_new = link.connection != board.connection || board.is_online && !link.online;
            if is_new {
                board.forget_connection();
            }
            board.connection = link.connection;
            board.is_online = link.online;
            board.takes_data = takes_data;
            is_new
        };
        if !is_new {
            return;
        }
        if let (Some(hosts), Some(contexts)) = (self.hosts(), self.contexts()) {
            for host in hosts.all() {
                contexts.stop(&host.machine_guid);
            }
            // Cloud took this agent for lost, and does not always ask for its nodes again
            if link.online
                && link.after_ping_timeout
                && let Some(local) = hosts.localhost()
            {
                self.tell_state(&local, AFTER_PING_TIMEOUT);
            }
        }
    }

    fn pass(&self, now: Duration) {
        let Some(hosts) = self.hosts() else {
            return;
        };
        let farewells = std::mem::take(&mut self.board.lock().farewells);
        for farewell in farewells {
            let sent = catch_unwind(AssertUnwindSafe(|| self.send_farewell(&farewell)));
            if !matches!(sent, Ok(Ok(()))) {
                self.board.lock().farewells.push(farewell);
            }
        }
        let due = self.board.lock().take_due(now);
        for (what, guid) in due {
            let Some(host) = hosts.by_guid(&guid) else {
                self.board.lock().remove(&guid);
                continue;
            };
            // one node that fails does not take the others of this pass with it
            let sent = catch_unwind(AssertUnwindSafe(|| match what {
                What::State => self.send_state(&host),
                What::Info => self.send_info_when_ready(&host),
                What::Collectors => self.send_collectors(&host),
                What::Manifest => self.send_manifest(&host),
                What::Check => self.check_contexts(&host),
            }));
            let Ok(sent) = sent else {
                let pause = self.restarts.lock().pause();
                let hostname = &host.info().hostname;
                tracing::error!(
                    "ACLK: telling Cloud the {what:?} of '{hostname}' panicked, again in {pause:?}"
                );
                self.mark(|board, now| {
                    let node = board.node(guid);
                    if what == What::Manifest {
                        // it was noted as sent before it went
                        node.manifest_sent = None;
                    }
                    node.arm(what, now + pause);
                });
                continue;
            };
            match sent {
                Ok(()) => {}
                // the answer of Cloud, or the next connection, brings it again
                Err(SendError::Offline) if what == What::State => {}
                Err(SendError::Offline | SendError::Busy) => {
                    self.mark(|board, now| board.node(guid).arm(what, now + SOON));
                }
                Err(e @ (SendError::NoTopic | SendError::TooBig)) => {
                    let hostname = &host.info().hostname;
                    tracing::error!("ACLK: cannot tell Cloud the {what:?} of '{hostname}': {e}");
                }
            }
        }
    }

    pub(crate) fn send(&self, message: Outbound<'_>) -> Result<(), SendError> {
        match self.line() {
            Some(line) => line.send(message),
            None => Err(SendError::Offline),
        }
    }

    pub(crate) fn status(&self, host: &Host) -> HostStatus {
        host.status(wall_clock().as_secs() as Seconds, self.settings.started)
    }

    /// Whether the node is live. A node that Cloud does not know is introduced instead; its state follows when it has an id.
    fn send_state(&self, host: &Arc<Host>) -> Result<(), SendError> {
        let guid = host.machine_guid;
        let is_asked = {
            let mut board = self.board.lock();
            std::mem::take(&mut board.node(guid).state_is_asked)
        };
        let status = self.status(host);
        let sent = match host.node_id.load_full() {
            None => self.introduce(host, status.hops.into()),
            Some(node_id) => {
                let is_waiting = status.ingest == IngestStatus::Initializing;
                let is_replicating = status.ingest == IngestStatus::Replicating;
                let has_heard = {
                    let mut board = self.board.lock();
                    board.node(guid).is_told_to_wait
                };
                if is_waiting || is_replicating {
                    // nothing else tells us when its data is there
                    self.mark(|board, now| {
                        board
                            .node(guid)
                            .arm(What::State, now + LOOK_WHILE_NOT_READY);
                    });
                }
                if !is_asked && (is_replicating || is_waiting && has_heard) {
                    return Ok(());
                }
                let sent = self.send(Outbound::NodeConnection {
                    node_id: *node_id,
                    live: status.is_live,
                    queryable: true,
                    hops: status.hops.into(),
                    capabilities: self.capabilities_of(host),
                });
                if sent.is_ok() {
                    self.board.lock().node(guid).is_told_to_wait = is_waiting;
                }
                sent
            }
        };
        if sent == Err(SendError::Busy) {
            self.board.lock().node(guid).state_is_asked |= is_asked;
        }
        sent
    }

    fn introduce(&self, host: &Host, hops: i32) -> Result<(), SendError> {
        let claim = *self.claim.lock();
        {
            let mut board = self.board.lock();
            let node = board.node(host.machine_guid);
            if node.is_unregistered {
                return Ok(());
            }
            node.asked_under = claim;
        }
        self.send(Outbound::CreateNodeInstance {
            machine_guid: &host.machine_guid_text,
            hostname: &host.info().hostname,
            hops,
        })?;
        // the message, or the answer, can get lost
        self.mark(|board, now| {
            let node = board.node(host.machine_guid);
            node.times_asked = node.times_asked.saturating_add(1);
            let again = now + pause_after(node.times_asked);
            node.arm(What::State, again);
        });
        Ok(())
    }

    pub(crate) fn send_farewell(&self, farewell: &Farewell) -> Result<(), SendError> {
        if farewell.claim != *self.claim.lock() {
            // for another space, which does not listen to this claim
            return Ok(());
        }
        self.send(Outbound::NodeConnection {
            node_id: farewell.node_id,
            live: false,
            queryable: false,
            hops: farewell.hops,
            capabilities: nd_cloud::NodeCapabilities::default(),
        })
        .or_else(|e| match e {
            SendError::Offline | SendError::Busy => Err(e),
            SendError::NoTopic | SendError::TooBig => Ok(()),
        })
    }

    fn send_info_when_ready(&self, host: &Arc<Host>) -> Result<(), SendError> {
        let is_offline = !host.is_online();
        {
            let labels = host.labels().version();
            let left = wall_clock().as_secs() as Seconds - host.last_disconnected();
            let mut board = self.board.lock();
            let node = board.node(host.machine_guid);
            let has_news = node.labels_sent.is_some_and(|sent| sent != labels);
            if is_offline && !node.info_is_wanted && !(has_news && left < LABELS_AFTER_LEAVING) {
                // it comes when the node does
                return Ok(());
            }
        }
        let is_loading = host.flags().contains(HostFlags::PENDING_CONTEXT_LOAD);
        let is_replicating = !is_offline && self.status(host).ingest == IngestStatus::Replicating;
        if host.node_id.load().is_none() || is_loading || is_replicating {
            let has_no_id = host.node_id.load().is_none();
            self.mark(|board, now| {
                let node = board.node(host.machine_guid);
                node.arm(What::Info, now + SOON);
                // once it was asked for, the repetition goes on by itself
                if has_no_id && node.times_asked == 0 && !node.is_unregistered {
                    node.arm(What::State, now + INTRODUCE_UNASKED);
                }
            });
            return Ok(());
        }
        self.send_info(host)
    }

    pub(crate) fn send_info(&self, host: &Arc<Host>) -> Result<(), SendError> {
        let Some(node_id) = host.node_id.load_full() else {
            return Ok(());
        };
        if !self.line().is_some_and(|line| line.takes_data()) {
            return Err(SendError::Offline);
        }
        let labels = host.labels().clone();
        let info = host.info().clone();
        describe::with_info(host, &info, &labels, &self.settings, |info| {
            self.send(Outbound::NodeInfo {
                node_id: *node_id,
                machine_guid: &host.machine_guid_text,
                child: !host.is_localhost,
                info,
                capabilities: self.capabilities_of(host),
            })
        })?;
        self.mark(|board, now| {
            let node = board.node(host.machine_guid);
            node.info_is_wanted = false;
            node.labels_sent = Some(labels.version());
            node.set(What::Collectors, now + SETTLE);
            node.arm(What::Manifest, now + SETTLE);
            if !node.is_unregistered {
                node.set(What::State, now + STATE_AFTER_INFO);
            }
        });
        Ok(())
    }

    fn send_collectors(&self, host: &Host) -> Result<(), SendError> {
        let Some(node_id) = host.node_id.load_full() else {
            return Ok(());
        };
        if !host.is_online() {
            // it comes again after the info of the node
            return Ok(());
        }
        describe::with_collectors(host, |collectors| {
            self.send(Outbound::NodeCollectors {
                node_id: *node_id,
                collectors,
            })
        })
    }

    /// An empty list is news too: the functions of a child are gone with it.
    fn send_manifest(&self, host: &Host) -> Result<(), SendError> {
        let (Some(node_id), Some(line)) = (host.node_id.load_full(), self.line()) else {
            // it comes again with the id
            return Ok(());
        };
        if !line.takes_manifests() {
            return Ok(());
        }
        let manifest = describe::functions_of(host)
            .map(|functions| functions.manifest())
            .unwrap_or_default();
        let key = |connection| Some((connection, describe::hash_of(&node_id, &manifest)));
        {
            let mut board = self.board.lock();
            let key = key(board.connection);
            let node = board.node(host.machine_guid);
            if node.manifest_sent == key {
                return Ok(());
            }
            node.manifest_sent = key;
        }
        let sent = describe::with_functions(&manifest, |functions| {
            self.send(Outbound::NodeManifest {
                node_id: *node_id,
                functions,
            })
        });
        if sent.is_err() {
            self.board.lock().node(host.machine_guid).manifest_sent = None;
        }
        sent
    }
}

async fn until(sleep: Option<Duration>) {
    match sleep {
        Some(time) => tokio::time::sleep(time).await,
        None => std::future::pending().await,
    }
}
