//! What a Netdata engine runs to be a node: the local channel to its agent
//! and a link manager, joined.
//!
//! [`Node::spawn`] attaches to the agent through `netdata-engine-channel`
//! with `accepts_links`. At the first attachment it makes the link manager
//! from the agent's identity; the manager then lives as long as the node.
//! Every link connection the agent hands over is accepted in a task of its
//! own, with the agent checking the stream API key. The parents the agent
//! reports give the manager its dial target. The hosts the agent receives
//! by streaming make the node's table, which is the manager's router: a call
//! that names one of them goes to its next hop. Losing the agent changes
//! nothing about the links, the target or the table; connections simply stop
//! arriving until it is back. Dropping the last [`Node`] (or [`Node::shutdown`])
//! closes every link, stops dialling and detaches; no task outlives it.

use std::path::PathBuf;
use std::sync::Arc;

mod hosts;
mod target;

pub use hosts::Host;

#[cfg(test)]
mod tests;

/// Where the agent is and how the links behave.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    /// The agent's channel socket, `$NETDATA_RUN_DIR/engine/channel.sock`.
    pub socket: PathBuf,
    /// A short name for the agent's logs.
    pub name: String,
    pub manager: netdata_engine_link::ManagerConfig,
}

/// Why a node stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Stopped {
    /// [`Node::shutdown`], or the last handle was dropped.
    #[error("the node was shut down")]
    Shutdown,
    /// A later attachment reported another machine GUID. An engine must not
    /// carry one node's links under another node's name.
    #[error("the agent is now node {reported}, not node {node}")]
    OtherNode { node: String, reported: String },
    /// The node's task ended without saying why.
    #[error("the node's task ended without a reason")]
    Abandoned,
}

#[derive(Default)]
struct State {
    local: Option<netdata_engine_link::LocalNode>,
    manager: Option<netdata_engine_link::Manager>,
    stopped: Option<Stopped>,
}

/// A running node. Clones share it; dropping the last one stops it, as
/// [`Node::shutdown`] does.
#[derive(Clone)]
pub struct Node {
    handle: Arc<Handle>,
}

struct Handle {
    stop: tokio_util::sync::CancellationToken,
    state: tokio::sync::watch::Receiver<State>,
    hosts: Arc<hosts::Table>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.handle.state.borrow();
        f.debug_struct("Node")
            .field("local", &state.local)
            .field("stopped", &state.stopped)
            .finish_non_exhaustive()
    }
}

impl Node {
    /// Attaches to the agent and runs the node; `services` are the services
    /// this engine offers every far engine, each with the callers it accepts.
    /// Must be called inside a tokio runtime.
    pub fn spawn(config: NodeConfig, services: netdata_engine_link::Services) -> Node {
        let channel_config = netdata_engine_channel::Config {
            socket: config.socket,
            name: config.name,
            accepts_links: true,
        };
        let (channel, events) = netdata_engine_channel::Channel::spawn(channel_config);
        let (follow, targets) = target::Follow::new();
        let (state_tx, state) = tokio::sync::watch::channel(State::default());
        let stop = tokio_util::sync::CancellationToken::new();
        let table = Arc::new(hosts::Table::default());

        let task = Task {
            manager_config: config.manager,
            services: Some(services),
            channel,
            events,
            state: state_tx,
            stop: stop.clone(),
            manager: None,
            follow,
            targets: Some(targets),
            tls: ServingTls::new(None),
            connections: tokio::task::JoinSet::new(),
            attached: false,
            failure: None,
            hosts: hosts::Writer::new(table.clone()),
        };
        tokio::spawn(task.run());

        Node {
            handle: Arc::new(Handle {
                stop,
                state,
                hosts: table,
            }),
        }
    }

    /// This node, once the agent has said who it is.
    pub fn local(&self) -> Option<netdata_engine_link::LocalNode> {
        self.handle.state.borrow().local.clone()
    }

    /// The link manager, once the node has attached for the first time; `None`
    /// before, and after the node stopped.
    pub fn manager(&self) -> Option<netdata_engine_link::Manager> {
        self.handle.state.borrow().manager.clone()
    }

    /// Waits for the link manager; `None` when the node stopped first.
    pub async fn wait_manager(&self) -> Option<netdata_engine_link::Manager> {
        let mut state = self.handle.state.clone();
        match state
            .wait_for(|s| s.manager.is_some() || s.stopped.is_some())
            .await
        {
            Ok(state) => state.manager.clone(),
            Err(_) => None,
        }
    }

    /// A copy of the table of hosts the agent receives by streaming, sorted
    /// by machine GUID: the last whole set the agent sent, with the changes
    /// since. Empty until the first set is complete.
    pub fn hosts(&self) -> Vec<Host> {
        self.handle.hosts.hosts()
    }

    /// Closes every link, stops dialling and detaches. [`Node::stopped`] says
    /// when that is done.
    pub fn shutdown(&self) {
        self.handle.stop.cancel();
    }

    /// Waits until the node has stopped, and says why.
    pub async fn stopped(&self) -> Stopped {
        let mut state = self.handle.state.clone();
        match state.wait_for(|s| s.stopped.is_some()).await {
            Ok(state) => state.stopped.clone().unwrap_or(Stopped::Abandoned),
            Err(_) => Stopped::Abandoned,
        }
    }
}

/// The serving TLS configuration of one attachment: built from the agent's
/// files when a connection first needs it, kept until the next attachment.
/// A failure is not kept, so the next connection tries again.
struct ServingTls {
    files: Option<netdata_engine_channel::LinkCertificate>,
    config: Option<Arc<rustls::ServerConfig>>,
}

impl ServingTls {
    fn new(files: Option<netdata_engine_channel::LinkCertificate>) -> ServingTls {
        ServingTls {
            files,
            config: None,
        }
    }

    fn config(&mut self) -> Option<Arc<rustls::ServerConfig>> {
        if let Some(config) = &self.config {
            return Some(config.clone());
        }
        let Some(files) = &self.files else {
            tracing::warn!(
                "a link connection can use TLS, but the agent named no certificate files"
            );
            return None;
        };

        match netdata_engine_link::server_config(&files.certificate, &files.key) {
            Ok(config) => {
                tracing::info!(
                    certificate = %files.certificate.display(),
                    "link serving TLS configuration loaded"
                );
                self.config = Some(config.clone());
                Some(config)
            }
            Err(err) => {
                tracing::warn!(
                    certificate = %files.certificate.display(),
                    key = %files.key.display(),
                    "cannot load the link serving TLS configuration: {err}"
                );
                None
            }
        }
    }

    /// What a connection is offered; `None` when it must be closed.
    fn offer(
        &mut self,
        passed: &netdata_engine_channel::PassedConnection,
    ) -> Option<netdata_engine_link::AcceptTls> {
        if passed.tls_required {
            return self.config().map(netdata_engine_link::AcceptTls::Required);
        }
        if passed.tls_available {
            let offer = match self.config() {
                Some(config) => netdata_engine_link::AcceptTls::Available(config),
                None => netdata_engine_link::AcceptTls::None,
            };
            return Some(offer);
        }
        Some(netdata_engine_link::AcceptTls::None)
    }
}

/// Admission asks the agent, with the rules of the `STREAM` request.
struct AgentAdmission {
    channel: netdata_engine_channel::Channel,
}

impl netdata_engine_link::Admission for AgentAdmission {
    async fn admit(
        &self,
        machine_guid: &str,
        _hostname: &str,
        api_key: &netdata_engine_link::ApiKey,
        client_ip: &str,
    ) -> Result<(), netdata_engine_link::Refusal> {
        let key = netdata_engine_channel::ApiKey::new(api_key.expose());
        let verdict = self
            .channel
            .validate_stream_key(&key, machine_guid, client_ip)
            .await;

        // The agent's reason is for this engine's log only.
        match verdict {
            Ok(netdata_engine_channel::KeyVerdict::Accepted) => Ok(()),
            Ok(netdata_engine_channel::KeyVerdict::Refused { reason }) => Err(
                netdata_engine_link::Refusal::new(format!("the agent refused the key: {reason}")),
            ),
            Err(err) => Err(netdata_engine_link::Refusal::new(format!(
                "the agent did not answer: {err}"
            ))),
        }
    }
}

/// One accepted connection, in its own task: the agent's answer to the key
/// check must not wait behind events, which arrive on the same connection.
async fn accept(
    manager: netdata_engine_link::Manager,
    passed: netdata_engine_channel::PassedConnection,
    tls: netdata_engine_link::AcceptTls,
    admission: AgentAdmission,
) {
    let netdata_engine_channel::PassedConnection {
        stream,
        client_ip,
        client_port,
        ..
    } = passed;

    // The manager logs the links it adopts.
    if let Err(err) = manager.accept(stream, &client_ip, tls, &admission).await {
        tracing::info!(
            client_ip,
            client_port,
            "link connection not accepted: {err}"
        );
    }
}

/// The reason of a failed try, compared by kind: the text of an error can
/// change from try to try while its cause stays the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FailureKind {
    reason: std::mem::Discriminant<netdata_engine_channel::DetachReason>,
    // An I/O error's kind tells a missing permission from a reset connection.
    io: Option<std::io::ErrorKind>,
}

impl FailureKind {
    fn of(reason: &netdata_engine_channel::DetachReason) -> FailureKind {
        let io = match reason {
            netdata_engine_channel::DetachReason::Io(err) => Some(err.kind()),
            _ => None,
        };

        FailureKind {
            reason: std::mem::discriminant(reason),
            io,
        }
    }
}

/// The task that receives the channel's events and owns everything else.
struct Task {
    manager_config: netdata_engine_link::ManagerConfig,
    // Taken when the manager is made.
    services: Option<netdata_engine_link::Services>,
    channel: netdata_engine_channel::Channel,
    events: tokio::sync::mpsc::Receiver<netdata_engine_channel::Event>,
    state: tokio::sync::watch::Sender<State>,
    stop: tokio_util::sync::CancellationToken,
    manager: Option<netdata_engine_link::Manager>,
    follow: target::Follow,
    // Given to the manager when it is made.
    targets: Option<tokio::sync::watch::Receiver<Option<netdata_engine_link::DialTarget>>>,
    tls: ServingTls,
    // The tasks of accepted connections.
    connections: tokio::task::JoinSet<()>,
    attached: bool,
    // The kind of the last failed try since the start or the last attachment.
    failure: Option<FailureKind>,
    // The only writer of the table.
    hosts: hosts::Writer,
}

impl Task {
    async fn run(mut self) {
        let reason = loop {
            tokio::select! {
                _ = self.stop.cancelled() => break Stopped::Shutdown,
                Some(done) = self.connections.join_next(), if !self.connections.is_empty() => {
                    if let Err(err) = done
                        && err.is_panic()
                    {
                        tracing::error!("a link connection task panicked: {err}");
                    }
                }
                event = self.events.recv() => match event {
                    Some(event) => {
                        if let Err(reason) = self.on_event(event) {
                            break reason;
                        }
                    }
                    None => break Stopped::Abandoned,
                },
            }
        };

        if let Some(manager) = &self.manager {
            manager.shutdown();
        }
        self.connections.shutdown().await;

        // Detaches: the channel's task ends with its last handle.
        let Task {
            channel,
            events,
            state,
            ..
        } = self;
        drop((channel, events));

        if reason != Stopped::Shutdown {
            tracing::error!("the node stopped: {reason}");
        }
        state.send_modify(|state| {
            state.manager = None;
            state.stopped = Some(reason);
        });
    }

    fn on_event(&mut self, event: netdata_engine_channel::Event) -> Result<(), Stopped> {
        match event {
            netdata_engine_channel::Event::Attached(identity) => self.on_attached(identity)?,
            netdata_engine_channel::Event::Connection(passed) => self.on_connection(passed),
            netdata_engine_channel::Event::Parents(parents) => self.follow.on_parents(&parents),
            netdata_engine_channel::Event::Nodes(nodes) => self.hosts.on_nodes(&nodes),
            netdata_engine_channel::Event::Detached(reason) => {
                let kind = FailureKind::of(&reason);

                // The channel tries again every few seconds: one line per streak
                // and per new reason, so that a missing agent does not fill the log.
                if self.attached {
                    tracing::info!("detached from the agent ({reason}); the links stay");
                    self.attached = false;
                } else if self.failure != Some(kind) {
                    tracing::info!("not attached to the agent: {reason}; trying again");
                } else {
                    tracing::debug!("not attached to the agent: {reason}");
                }
                self.failure = Some(kind);
            }
        }
        Ok(())
    }

    fn on_attached(&mut self, identity: netdata_engine_channel::Identity) -> Result<(), Stopped> {
        let machine_guid = identity.machine_guid.to_ascii_lowercase();

        match &self.manager {
            Some(_) => {
                let node = self.local_guid();
                if machine_guid != node {
                    return Err(Stopped::OtherNode {
                        node,
                        reported: machine_guid,
                    });
                }
            }
            None => self.make_manager(machine_guid, identity.hostname),
        }

        self.tls = ServingTls::new(identity.link_certificate);
        self.hosts.on_attached();
        self.attached = true;
        self.failure = None;
        Ok(())
    }

    fn local_guid(&self) -> String {
        let state = self.state.borrow();
        match &state.local {
            Some(local) => local.machine_guid.clone(),
            None => String::new(),
        }
    }

    fn make_manager(&mut self, machine_guid: String, hostname: String) {
        let local = netdata_engine_link::LocalNode {
            machine_guid,
            hostname,
        };
        let services = self.services.take().unwrap_or_default();
        let router = Arc::new(self.hosts.router(&local.machine_guid));
        let manager = netdata_engine_link::Manager::new(
            local.clone(),
            services,
            router,
            self.manager_config.clone(),
        );
        if let Some(targets) = self.targets.take() {
            manager.follow(targets);
        }

        tracing::info!(
            machine_guid = %local.machine_guid,
            hostname = %local.hostname,
            "the node's link manager is up"
        );
        self.manager = Some(manager.clone());
        self.state.send_modify(|state| {
            state.local = Some(local);
            state.manager = Some(manager);
        });
    }

    fn on_connection(&mut self, passed: netdata_engine_channel::PassedConnection) {
        let Some(manager) = &self.manager else {
            // The agent hands over connections only after its Welcome.
            tracing::debug!("a link connection before the first attachment was closed");
            return;
        };
        let Some(tls) = self.tls.offer(&passed) else {
            tracing::warn!(
                client_ip = passed.client_ip,
                client_port = passed.client_port,
                "link connection closed: the port requires TLS and no serving configuration is loaded"
            );
            return;
        };

        let admission = AgentAdmission {
            channel: self.channel.clone(),
        };
        self.connections
            .spawn(accept(manager.clone(), passed, tls, admission));
    }
}
