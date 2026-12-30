// SPDX-License-Identifier: GPL-3.0-or-later
//! Netdata Cloud: the connection of `nd-cloud`, and `nd-cloud-nodes`, which tells it about the nodes of this agent.
//!
//! - Needs: `[cloud]`, the claim in `cloud.d`, the claim that the metadata database has, and [`web::Front`](super::web::Front),
//!   which answers the queries of Cloud, also when the web server is off.
//! - Gives: [`Cloud`]. `nodes` hears of what changes, from the hooks of the model, functions, contexts, streaming and health;
//!   `line` knows the claim and the state of the connection.
//! - Runs: the connection is a task. A thread sends what the nodes have to tell. Another task looks each second at what has no
//!   event: the alerts, virtual nodes that come and go, and the state for the status file.
//! - Start: [`open`] before the first host, as the hooks of the model need it. [`join`] once there are hosts and contexts, before the web server:
//!   it loads the claim, or claims. [`start`] when all is ready, because Cloud asks at once.
//! - Stop: from [`Step::RefuseWork`] on queries are refused. [`Step::CloudSync`] ends what tells of nodes, and
//!   [`Step::CloudConnection`] says goodbye to Cloud.
//! - Commands: `reload-claiming-state`, `aclk-state`, `update-node-info`.

mod facts;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use nd_cloud::{Agent, CloudStatus, Commands as Orders, Scope};
use nd_cloud_nodes::{Joined, Nodes, Queries};
use nd_health::Health;
use nd_log::fatal;
use nd_model::Hosts;
use nd_stream_proto::handshake::HandshakeReason;
use tokio::runtime::Handle;
use uuid::Uuid;

use self::facts::Facts;
use super::contexts::Contexts;
use super::metadata::Metadata;
use super::streaming::Streaming;
use super::web::Front;
use crate::built;
use crate::commands::{Command, Commands};
use crate::frame::Parts;
use crate::protocol::Answer;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::{Guid, StatusFile};

/// Claiming asks Cloud. When it does not answer, the daemon starts without it, and claims meanwhile.
const CLAIMING_LIMIT: Duration = Duration::from_secs(10);
const EVERY: Duration = Duration::from_secs(1);
/// As C, after a plugin began to collect a virtual node or gave it up.
const VIRTUAL_NODE_DELAY: Duration = Duration::from_secs(1);
/// So long Cloud has to take the last messages. It must be less than [`Step::CloudConnection`] allows.
const FAREWELL: Duration = Duration::from_millis(2500);

#[derive(Clone)]
pub struct Cloud {
    pub nodes: Arc<Nodes>,
    pub line: nd_cloud::Cloud,
}

/// Cloud, which does not know streaming yet.
pub struct Opened {
    pub cloud: Cloud,
    facts: Arc<Facts>,
    orders: Orders,
}

/// What [`join`] uses up. Only [`Opened::connect`] gives it, so nobody can forget streaming.
pub struct Unjoined {
    orders: Orders,
}

impl Opened {
    /// Streaming is made later, as it asks for the claim. This comes before the first host.
    pub fn connect(self, streaming: &Arc<Streaming>) -> Unjoined {
        self.facts.connect(streaming);
        Unjoined {
            orders: self.orders,
        }
    }
}

fn configuration(settings: &Settings, guid: &Guid) -> nd_cloud::Config {
    const SECTION: &str = "cloud";
    let dirs = &settings.directories;
    let config = &settings.config;
    let proxy = config
        .exists(SECTION, "proxy")
        .then(|| config.get(SECTION, "proxy", ""));
    nd_cloud::Config {
        proxy,
        scope: if settings.logs.license_manager_only {
            Scope::LicenseManager
        } else {
            Scope::Full
        },
        query_workers: settings.cloud_query_threads(),
        query_stack_size: usize::try_from(settings.threads.stack_size).unwrap_or(1 << 20),
        conversation_log: settings.logs.cloud_conversation.is_some(),
        ..nd_cloud::Config::new(
            dirs.lib.clone(),
            dirs.config.clone(),
            guid.text.clone(),
            settings.registry_hostname(),
            built::VERSION.to_owned(),
        )
    }
}

/// Reads `cloud.conf`. Nothing goes over the network yet.
pub fn open(
    settings: &Arc<Settings>,
    hosts: &Arc<Hosts>,
    guid: &Guid,
    metadata: &Arc<Metadata>,
    front: &Arc<Front>,
    started: nd_base::Seconds,
) -> Opened {
    let stored_claim = match metadata.read(|reader| reader.claim_id(guid.uuid)) {
        Some(Ok(claim)) => claim,
        Some(Err(e)) => {
            tracing::error!("METADATA: cannot read the claim of this agent: {e}");
            None
        }
        None => None,
    };
    let facts = Arc::new(Facts::new(metadata.clone(), front.counters().clone()));
    let nodes = Nodes::new(
        nd_cloud_nodes::Settings {
            version: built::VERSION.to_owned(),
            release_channel: settings.release_channel().to_owned(),
            custom_info: settings.custom_dashboard_info(),
            started,
            stored_claim,
        },
        facts.clone(),
        hosts,
    );
    let web = settings.web_server();
    let queries = Queries {
        site: front.clone(),
        handler: front.clone(),
        headers: web.headers,
        gzip: web.gzip,
    };
    let config = configuration(settings, guid);
    let (line, orders) = nd_cloud::Cloud::new(config, nodes.clone(), Arc::new(queries));
    // netdata.conf shows the proxy that is used, but everybody may read that: without its password
    let proxy = line.conf_value("proxy");
    let shown = nd_mqtt::proxy::censor(proxy.as_deref().unwrap_or("env"));
    if settings.config.exists("cloud", "proxy") {
        settings.config.set("cloud", "proxy", &shown);
    } else {
        settings.config.get("cloud", "proxy", &shown);
    }
    Opened {
        cloud: Cloud { nodes, line },
        facts,
        orders,
    }
}

/// The claim is still being made.
type Claiming = tokio::task::JoinHandle<bool>;

/// What waits for [`start`].
pub struct Ready {
    cloud: Cloud,
    orders: Orders,
    claiming: Option<Claiming>,
}

fn commands_of(cloud: &Cloud, commands: &Commands) {
    let runtime = Handle::current();
    let line = cloud.line.clone();
    commands.on(Command::ReloadClaimingState, move |_| {
        Answer::ok(runtime.block_on(line.reload_claiming_state()))
    });
    let line = cloud.line.clone();
    commands.on(Command::AclkState, move |arguments| {
        Answer::ok(match arguments {
            "json" => line.state_json(),
            _ => line.state_text(),
        })
    });
    let nodes = cloud.nodes.clone();
    commands.on(Command::UpdateNodeInfo, move |_| {
        Answer::ok(nodes.update_node_info())
    });
}

/// Gives the nodes what needs them itself, and loads the claim, so that the parts that start later know it.
pub async fn join(
    cloud: Cloud,
    unjoined: Unjoined,
    contexts: &Contexts,
    health: &Arc<Health>,
    commands: &Commands,
) -> Ready {
    cloud.nodes.join(Joined {
        cloud: cloud.line.clone(),
        contexts: contexts.clone(),
        alerts: Some(health.clone()),
    });
    commands_of(&cloud, commands);
    let line = cloud.line.clone();
    let mut claiming = tokio::spawn(async move { line.load_claiming_state().await });
    let claiming = match tokio::time::timeout(CLAIMING_LIMIT, &mut claiming).await {
        Ok(Ok(_)) => None,
        Ok(Err(e)) => fatal!("loading the claim panicked: {e}"),
        Err(_) => {
            tracing::warn!("CLAIM: Netdata Cloud does not answer, the start goes on without it");
            Some(claiming)
        }
    };
    Ready {
        cloud,
        orders: unjoined.orders,
        claiming,
    }
}

/// Whom the look of each second needs.
pub struct Watched {
    pub hosts: Arc<Hosts>,
    pub health: Arc<Health>,
    pub streaming: Arc<Streaming>,
    pub status: Arc<StatusFile>,
}

struct Watch {
    cloud: Cloud,
    of: Watched,
    /// Those that a plugin collects.
    virtual_nodes: HashSet<Uuid>,
}

impl Watch {
    /// The model has no event for a plugin that takes a virtual node, or gives it up.
    fn virtual_nodes(&mut self) {
        for host in self.of.hosts.all() {
            let is_collected = host.is_virtual() && host.is_online();
            let has_changed = if is_collected {
                self.virtual_nodes.insert(host.machine_guid)
            } else {
                self.virtual_nodes.remove(&host.machine_guid)
            };
            if !has_changed {
                continue;
            }
            if !is_collected && !host.is_online() {
                // or two agents that collected it before could stream it to each other
                self.of
                    .streaming
                    .sender()
                    .stop(&host, HandshakeReason::VNODE_IS_STALE);
            }
            self.cloud.nodes.tell_state(&host, VIRTUAL_NODE_DELAY);
        }
    }

    fn look(&mut self) {
        let line = &self.cloud.line;
        let status = status(line.status());
        let claim_id = line.claim_id().unwrap_or_default().into_bytes();
        let node_id = self.cloud.nodes.local_node_id().map(Uuid::into_bytes);
        self.of.status.tell(|now| {
            now.cloud_status = status;
            now.claim_id = claim_id;
            now.node_id = node_id;
        });
        self.virtual_nodes();
        if self.cloud.line.online_for_data() {
            self.of.health.tell_cloud();
        }
    }
}

fn status(of: CloudStatus) -> nd_status_file::CloudStatus {
    use nd_status_file::CloudStatus as Saved;
    match of {
        CloudStatus::Online => Saved::Online,
        CloudStatus::Indirect => Saved::Indirect,
        CloudStatus::Available => Saved::Available,
        CloudStatus::Banned => Saved::Banned,
        CloudStatus::Offline => Saved::Offline,
    }
}

/// Connects, if the agent is claimed, or once it is.
pub fn start(parts: &mut Parts, ready: Ready, watched: Watched) {
    let Ready {
        cloud,
        orders,
        claiming,
    } = ready;
    let line = cloud.line.clone();
    parts.task(
        Step::CloudConnection,
        "connection to Cloud",
        |stopping| async move {
            if let Some(claiming) = claiming {
                tokio::select! {
                    () = stopping.cancelled() => return,
                    _ = claiming => {}
                }
            }
            let ending = async {
                stopping.cancelled().await;
                line.stop();
                tokio::time::sleep(FAREWELL).await;
                tracing::warn!("ACLK: Cloud did not take the last messages in time");
            };
            tokio::select! {
                () = line.run() => {}
                () = ending => {}
            }
        },
    );
    let (nodes, stopped) = (cloud.nodes.clone(), cloud.nodes.clone());
    let runtime = Handle::current();
    parts.thread(
        Step::CloudSync,
        "nodes for Cloud",
        "ACLKSYNC",
        move || stopped.stop(),
        move || nodes.run(&runtime, orders),
    );
    let mut watch = Watch {
        cloud,
        of: watched,
        virtual_nodes: HashSet::new(),
    };
    parts.every_blocking(Step::CloudSync, "alerts for Cloud", EVERY, move || {
        watch.look();
    });
}
