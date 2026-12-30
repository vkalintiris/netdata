// SPDX-License-Identifier: GPL-3.0-or-later
//! The connection to Netdata Cloud: claiming, authentication, the session and its messages.
//!
//! [`Cloud`] is the handle the daemon shares. [`Cloud::load_claiming_state`] reads (or makes) the
//! claim, and [`Cloud::run`] keeps the connection until [`Cloud::stop`]. Commands of Cloud arrive
//! on the channel given to [`Cloud::new`], HTTP queries go to the [`QueryExecutor`], messages are
//! sent with [`Cloud::send`], and [`Cloud::link`] tells when the connection comes and goes.
//! Facts about the daemon are asked of its [`Agent`].
//!
//! # What the caller must do
//!
//! - Read [`Commands`] all the time: what does not fit into [`Config::inbound_limit`] bytes is dropped.
//! - In [`QueryExecutor`], follow the [`QueryControl`]: cancel, deadline and scope.
//! - [`Cloud::send`] never blocks. On [`SendError::Busy`] send again later; on [`SendError::TooBig`] never.
//! - A new [`Link::connection`] is a new session, for which nothing was sent: send the states of the nodes again.
//!
//! `state.rs` has the states of the connection and who may change them, `link.rs` the task that does.

mod agent;
mod auth;
mod capas;
mod claim;
mod claim_api;
mod conf;
mod connect;
mod ini;
mod keys;
mod link;
mod messages;
mod query;
mod report;
mod restart;
mod state;
mod status;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nd_cloud_proto::{Topic, TxMessage};
use nd_mqtt::proxy::Selection;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

pub use agent::{
    Agent, AgentCapabilities, AlertSync, HttpReply, NodeCapabilities, NodeReport, Parent,
    QueryControl, QueryExecutor,
};
pub use claim::{ClaimError, ClaimRequest, system_certificates};
pub use claim_api::{ClaimApiReply, ClaimApiRequest};
pub use conf::DEFAULT_URL;
pub use messages::{Commands, Inbound, Outbound, SendError};
pub use nd_cloud_proto as proto;
pub use nd_mqtt::{Stats, tls::Roots};
pub use restart::Restarts;
pub use status::{AclkStatus, CloudStatus};

use conf::CloudConf;
use state::{State, Step};

/// `[cloud] scope`: what Cloud may see.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Full,
    /// Only the license manager: no metrics, alerts or nodes.
    LicenseManager,
}

/// How long to wait in the places where C waits a fixed time. Tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub banned_retry: Duration,
    pub bad_url: Duration,
    /// Between looks for a claim and its key.
    pub claim_poll: Duration,
    /// After the first failed claim request.
    pub claim_retry: Duration,
    /// Each HTTPS request before MQTT.
    pub https: Duration,
    /// How long a reload of the claim waits to be online.
    pub reload_wait: Duration,
    /// After the first panic of the connection; it grows from there.
    pub restart: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            banned_retry: Duration::from_secs(60),
            bad_url: Duration::from_secs(30),
            claim_poll: Duration::from_secs(1),
            claim_retry: Duration::from_millis(300),
            https: Duration::from_secs(30),
            reload_wait: Duration::from_secs(10),
            restart: Duration::from_secs(1),
        }
    }
}

/// Reads an environment variable.
pub type Environment = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Where the daemon keeps things, who it is, and the `[cloud]` section of `netdata.conf`.
#[derive(Clone)]
pub struct Config {
    pub varlib_dir: PathBuf,
    /// Where `claim.conf` is.
    pub user_config_dir: PathBuf,
    pub machine_guid: String,
    pub hostname: String,
    /// With its leading `v`.
    pub agent_version: String,
    /// `[cloud] proxy`, only when `netdata.conf` sets it: it wins over `cloud.conf`.
    pub proxy: Option<String>,
    pub scope: Scope,
    /// `[cloud] query threads`: queries running at once. They have threads of their own.
    pub query_workers: usize,
    /// Of each of these threads.
    pub query_stack_size: usize,
    /// Bytes of memory of the queries waiting for a worker or running; the next one is refused.
    /// There is no limit in number, as in C: Cloud asks for a big space in bursts of thousands.
    pub query_bytes: usize,
    /// No query starts and no message is taken while so many bytes wait to be sent: Cloud reads
    /// slowly, and all of it is in memory.
    pub send_backlog: usize,
    /// Bytes of commands that may wait for the higher layers; what comes over it is dropped. A
    /// parent with thousands of nodes gets as many commands at once.
    pub inbound_limit: usize,
    /// `[cloud] conversation log`: messages are logged to the source `aclk`.
    pub conversation_log: bool,
    /// Trusted certificates of the connection (not of claiming, which uses `cloud.d/trusted.pem`).
    pub tls_roots: Roots,
    /// The environment variables, for claiming and proxies.
    pub env: Environment,
    pub timing: Timing,
}

impl Config {
    /// The defaults for everything but the identity and the directories.
    pub fn new(
        varlib_dir: PathBuf,
        user_config_dir: PathBuf,
        machine_guid: String,
        hostname: String,
        agent_version: String,
    ) -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        Self {
            varlib_dir,
            user_config_dir,
            machine_guid,
            hostname,
            agent_version,
            proxy: None,
            scope: Scope::Full,
            query_workers: cpus.clamp(6, 256),
            query_stack_size: 8 * 1024 * 1024,
            query_bytes: 64 * 1024 * 1024,
            send_backlog: 64 * 1024 * 1024,
            inbound_limit: 64 * 1024 * 1024,
            conversation_log: false,
            tls_roots: Roots::System,
            env: Arc::new(|name| std::env::var(name).ok()),
            timing: Timing::default(),
        }
    }

    pub(crate) fn cloud_dir(&self) -> PathBuf {
        self.varlib_dir.join("cloud.d")
    }
}

/// The connection as watchers see it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Link {
    pub online: bool,
    /// Counts connections since the start: a change while online is a new session, for which
    /// nothing was sent yet.
    pub connection: u64,
    /// The previous connection ended with a ping timeout: send the local node's state again.
    pub after_ping_timeout: bool,
}

/// What the task of the connection is told. The claim is here only once the agent forgot the node ids of another one, so
/// that no session begins with them.
#[derive(Debug, Clone, Copy, Default)]
struct Control {
    stop: bool,
    claim_id: Option<Uuid>,
    reloads: u64,
}

struct Shared {
    config: Config,
    agent: Arc<dyn Agent>,
    client: nd_mqtt::Client,
    queries: Arc<query::Queries>,
    inbound: mpsc::UnboundedSender<(Inbound, usize)>,
    /// Bytes waiting in `inbound`.
    inbound_waiting: Arc<AtomicUsize>,
    dropped: AtomicU64,
    /// Cloud asked for contexts at least once.
    context_based: AtomicBool,
    conf: Mutex<CloudConf>,
    /// One claim or reload at a time.
    claiming: tokio::sync::Mutex<()>,
    state: Mutex<State>,
    control: watch::Sender<Control>,
    link: watch::Sender<Link>,
    /// The setting that was read last, and what it means.
    proxy: Mutex<Option<(String, Arc<Selection>)>>,
    session_key: Mutex<claim_api::SessionKey>,
    started: i64,
}

/// The guarded values stay consistent across a panic: they are plain assignments.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn epoch_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

pub(crate) fn epoch_seconds() -> i64 {
    (epoch_us() / 1_000_000) as i64
}

impl Shared {
    fn load_conf(&self) -> CloudConf {
        let c = &self.config;
        let mut conf = CloudConf::load(&c.cloud_dir(), &c.machine_guid, &c.hostname);
        self.apply_own_proxy(&mut conf);
        conf
    }

    /// The proxy of `netdata.conf` wins over that of `cloud.conf`, and over that of a claim.
    fn apply_own_proxy(&self, conf: &mut CloudConf) {
        if let Some(proxy) = &self.config.proxy {
            conf.set("proxy", proxy);
        }
    }

    /// Of the settings as they are now: a claim or a reload can change them.
    fn proxy(&self) -> Arc<Selection> {
        let value = lock(&self.conf).proxy().to_string();
        let mut known = lock(&self.proxy);
        if let Some((of, selection)) = &*known
            && *of == value
        {
            return selection.clone();
        }
        let source = match self.config.proxy {
            Some(_) => "netdata.conf [cloud]",
            None => "cloud.conf",
        };
        let selection =
            Selection::from_setting(&value, source, |name| (self.config.env)(name)).into();
        known.insert((value, selection)).1.clone()
    }

    /// `length` is that of the message on the wire.
    fn deliver(&self, message: Inbound, length: usize) {
        let size = length + size_of::<Inbound>();
        // only the connection task adds
        let waiting = self.inbound_waiting.load(Ordering::Relaxed);
        if waiting.saturating_add(size) <= self.config.inbound_limit {
            self.inbound_waiting.fetch_add(size, Ordering::Relaxed);
            if self.inbound.send((message, size)).is_ok() {
                return;
            }
        }
        let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::error!(
            "ACLK: the Agent is not keeping up with Cloud, dropped a command ({dropped} so far)"
        );
    }

    fn log_message(&self, direction: &str, topic: &str, name: &str, payload: &[u8]) {
        if !self.config.conversation_log {
            return;
        }
        let json = match name {
            "cmd" => String::from_utf8_lossy(payload).into_owned(),
            name => nd_cloud_proto::to_json(name, payload),
        };
        tracing::info!(
            source = "aclk",
            "direction:{direction} message:'{name}' topic:'{topic}' json:'{json}'"
        );
    }
}

impl query::Replier for Shared {
    fn session_id(&self) -> u64 {
        lock(&self.state).session_id()
    }

    fn publish_reply(&self, topic: &str, message: Vec<u8>) -> Result<(), SendError> {
        let state = lock(&self.state);
        if !state.online() {
            return Err(SendError::Offline);
        }
        // still under the lock, as in `Cloud::send`
        self.client.publish(topic, message)?;
        Ok(())
    }

    fn backlog(&self) -> usize {
        self.client.stats().tx_bytes_queued
    }
}

/// The handle of the Cloud connection. Cheap to clone.
#[derive(Clone)]
pub struct Cloud(Arc<Shared>);

impl Cloud {
    /// Reads `cloud.conf` and writes a new session key; nothing else happens until
    /// [`load_claiming_state`](Self::load_claiming_state) and [`run`](Self::run). The receiver
    /// gets the commands of Cloud.
    pub fn new(
        config: Config,
        agent: Arc<dyn Agent>,
        executor: Arc<dyn QueryExecutor>,
    ) -> (Self, Commands) {
        let (inbound, queue) = mpsc::unbounded_channel();
        let inbound_waiting = Arc::new(AtomicUsize::new(0));
        let commands = Commands {
            queue,
            waiting: inbound_waiting.clone(),
        };
        let queries = query::Queries::new(
            executor,
            query::Limits {
                workers: config.query_workers,
                bytes: config.query_bytes,
                backlog: config.send_backlog,
                stack_size: config.query_stack_size,
            },
            config.scope,
        );
        let session_key =
            claim_api::SessionKey::new(config.varlib_dir.join("netdata_random_session_id"));
        let conf = Mutex::new(CloudConf::default());
        let shared = Shared {
            agent,
            client: nd_mqtt::Client::new(nd_mqtt::ClientConfig::default()),
            queries,
            inbound,
            inbound_waiting,
            dropped: AtomicU64::new(0),
            context_based: AtomicBool::new(false),
            conf,
            claiming: tokio::sync::Mutex::new(()),
            state: Mutex::new(State::new()),
            control: watch::Sender::new(Control::default()),
            link: watch::Sender::new(Link::default()),
            proxy: Mutex::new(None),
            session_key: Mutex::new(session_key),
            started: epoch_seconds(),
            config,
        };
        *lock(&shared.conf) = shared.load_conf();
        (Self(Arc::new(shared)), commands)
    }

    /// Keeps the Agent connected while it is claimed. Returns after [`stop`](Self::stop), when
    /// Cloud has been told. Call once.
    pub async fn run(&self) {
        let shared = &self.0;
        let mut restarts = Restarts::new(shared.config.timing.restart);
        let mut control = shared.control.subscribe();
        while restart::unless_panicked(link::run(shared)).await.is_none() {
            // the panic dropped the connection, without a word to Cloud
            shared.advance(Step::End(Some(AclkStatus::OFFLINE)));
            let pause = restarts.pause();
            tracing::error!(
                "ACLK: the connection to Netdata Cloud panicked, it is started again in {pause:?}"
            );
            let stopped = control.wait_for(|control| control.stop);
            if tokio::time::timeout(pause, stopped).await.is_ok() {
                return;
            }
        }
    }

    /// Ends [`run`](Self::run) with an orderly disconnect (up to 6 s).
    pub fn stop(&self) {
        self.0.control.send_modify(|c| c.stop = true);
        // queries of a lost session may still run
        self.0.queries.cancel_all();
    }

    pub fn link(&self) -> watch::Receiver<Link> {
        self.0.link.subscribe()
    }

    pub fn online(&self) -> bool {
        lock(&self.0.state).online()
    }

    /// Online, and the scope lets Cloud have metrics, alerts and nodes.
    pub fn online_for_data(&self) -> bool {
        self.online() && self.0.config.scope == Scope::Full
    }

    /// This Agent's own claim id.
    pub fn claim_id(&self) -> Option<Uuid> {
        lock(&self.0.state).claim_id
    }

    /// The claim id of the local node: the parent's when there is none of its own, or when offline.
    pub fn effective_claim_id(&self) -> Option<Uuid> {
        let parent = self.0.agent.parent().claim_id;
        let state = lock(&self.0.state);
        match (state.claim_id, parent) {
            (None, parent) => parent,
            (Some(_), Some(parent)) if !state.online() => Some(parent),
            (own, _) => own,
        }
    }

    /// Whether `claim_id`, hyphenated or not, is this Agent's claim; with `or_parent`, the
    /// parent's counts too. For requests that prove they come through Cloud.
    pub fn claim_id_matches(&self, claim_id: &str, or_parent: bool) -> bool {
        let Some(given) = nd_text::uuid::parse(claim_id)
            .or_else(|| nd_text::uuid::parse_compact(claim_id))
            .map(Uuid::from_bytes)
            .filter(|id| !id.is_nil())
        else {
            return false;
        };
        self.claim_id() == Some(given) || or_parent && self.0.agent.parent().claim_id == Some(given)
    }

    /// Why the Agent is not claimed.
    pub fn claim_failure(&self) -> String {
        self.claim_failure_of(&lock(&self.0.state)).to_string()
    }

    fn claim_failure_of<'a>(&self, state: &'a State) -> &'a str {
        state
            .claim_failure
            .as_deref()
            .unwrap_or("Agent is not claimed yet")
    }

    /// `cloud.conf` `url`.
    pub fn url(&self) -> String {
        lock(&self.0.conf).url().to_string()
    }

    /// An option of `cloud.conf` `[global]`, for `netdatacli read-config`.
    pub fn conf_value(&self, name: &str) -> Option<String> {
        lock(&self.0.conf).get(name).map(str::to_string)
    }

    /// `netdatacli write-config`: in memory only, until the next claim or reload. The next attempt to
    /// connect uses it; a session that is there stays.
    pub fn set_conf_value(&self, name: &str, value: &str) {
        lock(&self.0.conf).set(name, value);
    }

    /// Value of the `_aclk_proxy` host label: `none`, `HTTP`, `SOCKS5` or `SOCKS5H`.
    pub fn proxy_label(&self) -> &'static str {
        self.0.proxy().label()
    }

    pub fn stats(&self) -> Stats {
        self.0.client.stats()
    }

    /// Whether much waits to be sent, so that who has a lot to tell should wait too.
    pub fn is_backed_up(&self) -> bool {
        query::Replier::backlog(&*self.0) >= self.0.config.send_backlog / 4
    }

    pub fn reset_byte_counters(&self) {
        self.0.client.reset_byte_counters();
    }

    /// Queues a message. Never blocks. Busy also while as much waits as
    /// [`Config::send_backlog`]: the client counts packets, not what is in them.
    pub fn send(&self, message: Outbound<'_>) -> Result<(), SendError> {
        if query::Replier::backlog(&*self.0) >= self.0.config.send_backlog {
            return Err(SendError::Busy);
        }
        let agent = self.0.agent.capabilities();
        let (claim_id, session_id) = {
            let state = lock(&self.0.state);
            if !state.online() {
                return Err(SendError::Offline);
            }
            let claim_id = state.claim_id.ok_or(SendError::Offline)?;
            (claim_id.to_string(), state.session_id())
        };
        let (kind, payload) = message.encode(&messages::SendContext {
            claim_id: &claim_id,
            session_id,
            now: epoch_us().into(),
            agent,
        });
        let topic = self.topic(kind)?;
        self.0
            .log_message("OUTGOING", &topic, kind.name(), &payload);
        // The session can have ended since. The lock stays until the message is queued, so that no goodbye and no
        // hello comes in between. The client only queues, and knows nothing of this lock.
        let state = lock(&self.0.state);
        if !state.online() || state.session_id() != session_id {
            return Err(SendError::Offline);
        }
        self.0.client.publish(&topic, payload)?;
        Ok(())
    }

    fn topic(&self, kind: TxMessage) -> Result<String, SendError> {
        let state = lock(&self.0.state);
        if !state.online() {
            return Err(SendError::Offline);
        }
        let topic = state.topic(kind.topic()).ok_or(SendError::NoTopic)?;
        Ok(topic.to_string())
    }

    /// Whether Cloud gave a topic for this connection (older ones have none for manifests).
    pub fn has_topic(&self, topic: Topic) -> bool {
        lock(&self.0.state).topic(topic).is_some()
    }
}
