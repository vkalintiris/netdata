// SPDX-License-Identifier: GPL-3.0-or-later
//! The web server with the API, the dashboard and `/netdata.conf`.
//!
//! - Needs: `[web]`, and for each endpoint the part that answers it.
//! - Gives: the port. Children, dashboards, Cloud and MCP clients come through it.
//! - Start: twice. The sockets are opened by [`Bound::open`] before the change of user; what connects then waits in the
//!   queue of the kernel. [`start`] serves them, after all that endpoints need. Stop: [`Step::ExportersHealthWeb`],
//!   which closes the sockets, ends the WebSocket sessions and lets running requests finish.
//! - With `[web] mode = none` there are no sockets, but still the API: Cloud asks it through [`Front`].
//! - MCP: `nd-mcp`, over HTTP, events and WebSocket. Its key is a file in the library directory. The other protocols of
//!   WebSocket in C, `echo` and `jsonrpc`, only repeat what they get; they are not here.

mod facts;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use nd_api::endpoints::{
    Aclk, AgentView, AllMetricsEndpoint, Badge, BearerGetToken, BearerProtection, ChartV1,
    ChartsV1, ClaimEndpoint, ConfigEndpoint, ContextV1, Data, Describe, FunctionCalls,
    FunctionEndpoint, FunctionsEndpoint, FunctionsV1, HealthFacts, InfoV1, Manage, ManagementKey,
    Me, MetricWeights, ModelAlerts, ProgressEndpoint, RegistryEndpoint, RuleAnswers,
    Settings as SettingsFile, StreamInfo, WeightsShape, What, register_api_calls,
};
use nd_api::selection::QueryData;
use nd_api::{
    ApiError, BearerTokens, Call, Control, Endpoint, Hosts as _, QueryCounter, QuerySource, Reply,
    Router, Site, Transactions,
};
use nd_cloud_nodes::Serve;
use nd_config::Config;
use nd_exporting::ModelSource;
use nd_functions::Functions;
use nd_health::Health;
use nd_http::{
    Bearer, Completed, Handler, Lane, Limits, Load, Protocol, Request, Response, Server,
    ServerError, Session, StaticFiles, StreamReply,
};
use nd_mcp::PreviewKey;
use nd_model::Hosts;
use nd_promql::Api;
use nd_promql_store::{Contexts as PromqlContexts, Samples};
use nd_pulse::Counters;
use nd_query::Smoothing;
use nd_registry::Registry;
use nd_status_file::ExitReason;
use nd_system_info::{BuildInfo, SystemField};
use nd_text::{JsonOptions, JsonWriter};
use tokio::runtime::Handle;
use uuid::Uuid;

pub use self::facts::Known;
use self::facts::{Facts, Nodes};
use super::alerts::Rules;
use super::contexts::Contexts;
use super::ml::{self, Ml};
use super::model::functions_of;
use super::storage;
use super::streaming::Streaming;
use crate::frame::Parts;
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::StatusFile;

/// What one query may take: more cells do not fit into an answer that anybody can use.
const MAX_CELLS: usize = 20_000_000;
/// How long PromQL queries have to notice that the daemon stops.
const PROMQL_PATIENCE: Duration = Duration::from_secs(3);

const METHODS_TIMEOUT: Duration = Duration::from_secs(60);

type Promql = Arc<Api<PromqlContexts, Samples>>;

struct Web {
    site: Site,
    files: StaticFiles,
    tokens: Arc<BearerTokens>,
    streaming: Arc<Streaming>,
    mcp: Arc<nd_mcp::Server>,
    preview_key: Option<Arc<PreviewKey>>,
}

impl Web {
    fn identify(&self, token: &str) -> Bearer {
        let is_key = |key: &Arc<PreviewKey>| key.verify(token.as_bytes());
        if self.preview_key.as_ref().is_some_and(is_key) {
            return Bearer::McpPreviewKey;
        }
        self.tokens.lookup(token)
    }
}

/// The handler that the server and Cloud have from the beginning. It is filled when the parts are ready.
#[derive(Default)]
pub struct Front {
    web: OnceLock<Web>,
    /// For the charts of the daemon.
    counters: OnceLock<Arc<Counters>>,
}

impl Handler for Front {
    fn lane(&self, request: &Request) -> Lane {
        self.web
            .get()
            .map_or(Lane::Light, |web| web.site.lane(request))
    }

    fn handle(&self, request: &Request, response: &mut Response) {
        match self.web.get() {
            Some(web) => web.site.serve(&web.files, request, response),
            None => response.code = 503,
        }
    }

    fn bearer(&self, token: &str) -> Bearer {
        self.web
            .get()
            .map_or(Bearer::Unknown, |web| web.identify(token))
    }

    fn bearer_protected(&self) -> bool {
        self.web.get().is_some_and(|web| web.tokens.is_protected())
    }

    fn stream(&self, request: &Request) -> StreamReply {
        let receivers = self.web.get().and_then(|web| web.streaming.receivers());
        match receivers {
            Some(receivers) => receivers.accept(request),
            None => StreamReply::Refuse {
                code: 503,
                body: Vec::new(),
            },
        }
    }

    fn websocket(&self, request: &Request, protocol: Protocol) -> Option<Box<dyn Session>> {
        let web = self.web.get()?;
        (protocol == Protocol::Mcp).then(|| web.mcp.websocket(request))
    }

    fn completed(&self, request: &Request, done: &Completed) {
        if let Some(web) = self.web.get() {
            web.site.transactions.sent(request.transaction, done.sent);
        }
        if let Some(counters) = self.counters.get() {
            counters.request_completed(done.prepare + done.send, done.size, done.sent);
            counters.web_bytes(done.received, done.wire);
        }
        log_access(request, done);
    }

    fn connected(&self) {
        if let Some(counters) = self.counters.get() {
            counters.client_connected();
        }
    }

    fn disconnected(&self) {
        if let Some(counters) = self.counters.get() {
            counters.client_disconnected();
        }
    }
}

impl Serve for Front {
    fn serve(&self, request: &Request, control: Control<'_>, response: &mut Response) {
        match self.web.get() {
            Some(web) => web.site.serve_cloud(request, control, response),
            None => response.code = 503,
        }
    }
}

/// A line of access.log.
fn log_access(request: &Request, done: &Completed) {
    let user = &request.auth;
    let us = |d: std::time::Duration| u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
    let url = request.url_for_log();
    macro_rules! access {
        ($log:ident, $priority:literal) => {
            tracing::$log!(
                source = "access",
                priority = $priority,
                conn = request.client.id,
                transaction = %request.transaction.simple(),
                node = request.client.host,
                req_method = request.method.name(),
                request = %url,
                code = done.code,
                sent_bytes = done.sent,
                size_bytes = done.size,
                prep_ut = us(done.prepare),
                sent_ut = us(done.send),
                total_ut = us(done.prepare + done.send),
                src_ip = request.client.ip,
                src_port = request.client.port,
                src_forwarded_for = request.forwarded_for,
                account = %user.account_id.simple(),
                user = user.user_name,
                role = user.role.name(),
                permissions = format!("{:#x}", user.access),
            )
        };
    }
    match done.code {
        500.. => access!(error, "emergency"),
        400.. => access!(warn, "warning"),
        300.. => access!(info, "notice"),
        _ => access!(info, "info"),
    }
}

/// The open sockets, and the server that waits for its handler.
#[derive(Default)]
pub struct Bound {
    /// None with `[web] mode = none`.
    server: Option<Server>,
    front: Arc<Front>,
}

impl Bound {
    pub fn open(config: nd_http::Config, limits: Limits) -> Result<Self, ServerError> {
        let front = Arc::new(Front::default());
        Ok(Self {
            server: Some(Server::bind(config, front.clone())?.with_limits(limits)),
            front,
        })
    }

    /// How busy the server is, also while it runs.
    pub fn load(&self) -> Option<Load> {
        self.server.as_ref().map(Server::load)
    }

    pub fn front(&self) -> &Arc<Front> {
        &self.front
    }

    /// Whom to tell of clients and requests.
    pub fn count(&self, counters: Arc<Counters>) {
        // there is one
        let _ = self.front.counters.set(counters);
    }
}

/// What the endpoints that are joined need.
pub struct Needs {
    pub settings: Arc<Settings>,
    pub guid: Uuid,
    pub status: Arc<StatusFile>,
    pub functions: Arc<Functions>,
    pub registry: Arc<Registry>,
    pub hosts: Arc<Hosts>,
    pub contexts: Contexts,
    pub storage: Arc<storage::Joined>,
    pub build: Arc<BuildInfo>,
    pub ml: Option<Arc<Ml>>,
    pub health: Arc<Health>,
    pub rules: Arc<Rules>,
    /// Queries of users that run now.
    pub queries: Arc<AtomicUsize>,
    pub counters: Arc<Counters>,
    pub all_metrics: AllMetricsEndpoint<ModelSource>,
    pub known: Known,
}

/// The windows of single and double exponential smoothing. C names both after the second.
fn smoothing(config: &Config) -> Smoothing {
    const USUAL: i64 = 15;
    let window = |name| {
        let mut value = config.get_number("web", name, USUAL);
        if value <= 1 {
            value = USUAL;
            config.set_number("web", name, value);
        }
        value
    };
    Smoothing {
        ses_max_window: window("ses max tg_des_window"),
        des_max_window: window("des max tg_des_window"),
    }
}

/// Counts the queries of users while they run: nothing is trained meanwhile.
struct Querying<H> {
    handler: H,
    running: Arc<AtomicUsize>,
}

impl<H: nd_api::Handler> nd_api::Handler for Querying<H> {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        struct Running<'a>(&'a AtomicUsize);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.running.fetch_add(1, Ordering::Relaxed);
        let _running = Running(&self.running);
        self.handler.handle(call)
    }
}

/// Tells the charts of the daemon what queries cost.
struct Costs(Arc<Counters>);

impl QueryCounter for Costs {
    fn queried(&self, source: QuerySource, metrics: u64, read: u64, made: u64) {
        let source = match source {
            QuerySource::Data => nd_pulse::QuerySource::Data,
            QuerySource::Weights => nd_pulse::QuerySource::Weights,
            QuerySource::Badge => nd_pulse::QuerySource::Badge,
        };
        self.0.queries(source, metrics, read, made);
    }
}

/// `/api/v1/ml_info`
struct MlInfo(Arc<Hosts>);

impl nd_api::Handler for MlInfo {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let mut json = JsonWriter::new(JsonOptions::default());
        if let Some(host) = self.0.by_guid(&call.caller.host.machine_guid) {
            Ml::write_detection(&host, &mut json);
        }
        Ok(Reply::json(json.finalize()))
    }
}

/// `/api/v3/claim`. The node id of this agent changes with a claim, so its endpoint is made for each call.
struct Claim {
    nodes: Arc<Nodes>,
    cloud: nd_cloud::Cloud,
    runtime: Handle,
    is_docker: bool,
}

impl nd_api::Handler for Claim {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let endpoint = ClaimEndpoint {
            agent: self.nodes.localhost(),
            cloud: self.cloud.clone(),
            runtime: self.runtime.clone(),
            docker: self.is_docker,
        };
        endpoint.handle(call)
    }
}

/// `/api/v3/bearer_protection`, as [`Claim`].
struct Protection {
    nodes: Arc<Nodes>,
    cloud: Arc<dyn nd_api::Cloud>,
    tokens: Arc<BearerTokens>,
}

impl nd_api::Handler for Protection {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let endpoint = BearerProtection {
            agent: self.nodes.localhost(),
            cloud: self.cloud.clone(),
            tokens: self.tokens.clone(),
        };
        endpoint.handle(call)
    }
}

/// The endpoint that is also a function for parents.
struct SharedToken(Arc<BearerGetToken>);

impl nd_api::Handler for SharedToken {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        self.0.handle(call)
    }
}

/// Counts what is asked for, by the format of the answer.
struct Counted {
    metrics: AllMetricsEndpoint<ModelSource>,
    facts: Arc<Facts>,
}

impl nd_api::Handler for Counted {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        let hits = &self.facts.hits;
        self.facts.hit(match call.params.get("format") {
            None | Some("shell") => &hits.shell,
            Some("json") => &hits.json,
            Some(_) => &hits.prometheus,
        });
        self.metrics.handle(call)
    }
}

/// The key that opens MCP while the agent is claimed. It is made once.
fn preview_key(lib: &Path, cloud: nd_cloud::Cloud) -> Option<Arc<PreviewKey>> {
    match PreviewKey::open(lib, move || cloud.claim_id().is_some()) {
        Ok(key) => {
            tracing::info!(
                "MCP: Developer preview API key initialized. Location: {}",
                key.path().display()
            );
            Some(Arc::new(key))
        }
        Err(e) => {
            tracing::error!("MCP: Failed to initialize API key system: {e}");
            None
        }
    }
}

fn promql(needs: &Needs) -> Promql {
    let settings = &needs.settings;
    let options = nd_promql::Settings::from_config(&settings.config, settings.facts.stream_parent);
    let samples = Samples::new(needs.hosts.clone(), needs.storage.engine.clone());
    let contexts = PromqlContexts::new(needs.hosts.clone(), needs.contexts.clone());
    Arc::new(Api::new(contexts, samples, options))
}

fn site(needs: Needs, promql: &Promql, runtime: Handle) -> Web {
    let Needs {
        settings,
        guid,
        status,
        functions,
        registry,
        hosts,
        contexts,
        storage,
        build,
        ml,
        health,
        rules,
        queries,
        counters,
        all_metrics,
        known,
    } = needs;
    let lib = &settings.directories.lib;
    let nodes = known.nodes.clone();
    let tokens = Arc::new(BearerTokens::open(lib, guid, settings.bearer_protection()));
    let transactions = Transactions::new();
    let alerts = Arc::new(HealthFacts {
        health: health.clone(),
        hosts: hosts.clone(),
    });
    let started = known.started;
    let streaming = known.streaming.clone();
    let cloud = known.cloud.clone();
    let as_cloud: Arc<dyn nd_api::Cloud> = Arc::new(cloud.clone());
    let facts = Arc::new(Facts::new(&settings, known));
    let nodes_version = facts.nodes_version.clone();
    let data = Arc::new(QueryData {
        hosts: hosts.clone(),
        contexts: contexts.clone(),
        agents: nodes.clone(),
        health: alerts.clone(),
        smoothing: smoothing(&settings.config),
        max_cells: MAX_CELLS,
        threads: settings.threads.cpus,
        nodes_version: Box::new(move || nodes_version.load(Ordering::Relaxed)),
        transactions: transactions.clone(),
    });
    let view = Arc::new(AgentView {
        hosts: hosts.clone(),
        contexts,
        build,
        cloud: as_cloud.clone(),
        bearer: tokens.clone(),
        alerts: alerts.clone(),
        streams: streaming.clone(),
        ml: Arc::new(ml::Facts {
            ml,
            streaming: streaming.clone(),
            started,
        }),
        agent: facts.clone(),
    });
    let describe = |what| Describe {
        what,
        view: view.clone(),
    };
    let context = |single| ContextV1 {
        view: view.clone(),
        daemon: facts.clone(),
        single,
    };
    let weights = |shape| Querying {
        handler: MetricWeights {
            data: data.clone(),
            shape,
            transactions: transactions.clone(),
        },
        running: queries.clone(),
    };
    let samples = || Querying {
        handler: Data(data.clone()),
        running: queries.clone(),
    };
    let calls = || FunctionCalls {
        functions: functions.clone(),
        nodes: nodes.clone(),
        runtime: runtime.clone(),
        transactions: transactions.clone(),
    };
    let get_token = Arc::new(BearerGetToken {
        cloud: as_cloud.clone(),
        tokens: tokens.clone(),
        children: Arc::new(calls()),
    });
    let mut is_docker = false;
    if let Some(localhost) = hosts.localhost() {
        let info = localhost.info();
        is_docker = info.system.get(SystemField::Container) == Some("docker");
        if let Some(own) = functions_of(&localhost) {
            register_api_calls(&own, info.hostname.to_string(), transactions.clone());
            get_token.clone().register(&own, nodes.clone());
        }
    }

    let key = settings.config.get_filename(
        "registry",
        "netdata management api key file",
        &lib.join("netdata.api.key"),
    );
    let manage = Manage {
        key: ManagementKey::open(&key),
        health: alerts,
    };

    let costs: Arc<dyn QueryCounter> = Arc::new(Costs(counters));
    let preview_key = preview_key(lib, cloud.clone());
    let protected = tokens.clone();
    let mcp = nd_mcp::Server::new(nd_mcp::Deps {
        data: data.clone(),
        view: view.clone(),
        functions: calls(),
        alerts: Arc::new(ModelAlerts::new(&health, &view)),
        version: crate::built::VERSION.to_owned(),
        preview_key: preview_key.clone(),
        bearer_protected: Box::new(move || protected.is_protected()),
        counter: Some(costs.clone()),
    });
    let rules: Arc<dyn RuleAnswers> = rules;

    let state = facts.clone();
    let mut router = Router::new()
        .on(Endpoint::Me, Me)
        .on(Endpoint::Settings, SettingsFile::new(lib))
        .on(Endpoint::DataV1, samples())
        .on(Endpoint::Data, samples())
        .on(Endpoint::WeightsV1, weights(WeightsShape::Contexts))
        .on(
            Endpoint::MetricCorrelations,
            weights(WeightsShape::Correlations),
        )
        .on(Endpoint::Weights, weights(WeightsShape::Multinode))
        .on(Endpoint::Badge, Badge(data.clone()))
        .on(Endpoint::Contexts, describe(What::Contexts))
        .on(Endpoint::Search, describe(What::Search))
        .on(Endpoint::Nodes, describe(What::Nodes))
        .on(Endpoint::NodeInstances, describe(What::NodeInstances))
        .on(Endpoint::Info, describe(What::Info))
        .on(Endpoint::Versions, describe(What::Versions))
        .on(
            Endpoint::StreamInfo,
            StreamInfo {
                hosts: nodes.clone(),
                streams: streaming.clone(),
            },
        )
        .on(Endpoint::StreamPath, describe(What::StreamPath))
        .on(Endpoint::ContextV1, context(true))
        .on(Endpoint::ContextsV1, context(false))
        .on(
            Endpoint::Charts,
            ChartsV1 {
                view: view.clone(),
                daemon: facts.clone(),
            },
        )
        .on(Endpoint::Chart, ChartV1(view.clone()))
        .on(
            Endpoint::InfoV1,
            InfoV1 {
                view: view.clone(),
                daemon: facts.clone(),
            },
        )
        .on(
            Endpoint::AllMetrics,
            Counted {
                metrics: all_metrics,
                facts: facts.clone(),
            },
        )
        .on(Endpoint::Function, FunctionEndpoint(calls()))
        .on(Endpoint::FunctionsV1, FunctionsV1(nodes.clone()))
        .on(
            Endpoint::Functions,
            FunctionsEndpoint::new(view.clone(), nodes.clone()),
        )
        .on(Endpoint::Config, ConfigEndpoint(calls()))
        .on(
            Endpoint::Registry,
            RegistryEndpoint {
                registry,
                hosts: nodes.clone(),
                tokens: tokens.clone(),
                facts,
            },
        );
    router = router
        .on(Endpoint::Aclk, Aclk(state))
        .on(
            Endpoint::Claim,
            Claim {
                nodes: nodes.clone(),
                cloud,
                runtime: runtime.clone(),
                is_docker,
            },
        )
        .on(
            Endpoint::BearerProtection,
            Protection {
                nodes: nodes.clone(),
                cloud: as_cloud,
                tokens: tokens.clone(),
            },
        )
        .on(Endpoint::BearerGetToken, SharedToken(get_token));
    router = router.on(
        Endpoint::Progress,
        ProgressEndpoint {
            transactions: transactions.clone(),
            ask_function: Box::new(move |transaction| {
                functions.request_progress(transaction);
            }),
        },
    );
    router = router
        .promql(promql, u32::try_from(storage.tiers.len()).unwrap_or(1))
        .alerts(&health, &view)
        .alert_rules(&rules)
        .on(Endpoint::Manage, manage)
        .on(Endpoint::MlInfo, MlInfo(hosts))
        .count_queries(costs);
    let files = StaticFiles::new(settings.directories.web.clone());
    Web {
        site: Site {
            hosts: nodes,
            router,
            transactions,
            netdata_conf: Box::new(move || settings.generated().into_bytes()),
            mcp: Some(mcp.clone()),
            stopping: Box::new(move || status.exit.get() != ExitReason::NONE),
        },
        files,
        tokens,
        streaming,
        mcp,
        preview_key,
    }
}

/// The nodes for [`Known`].
pub fn nodes(hosts: &Arc<Hosts>) -> Arc<Nodes> {
    Arc::new(Nodes(hosts.clone()))
}

/// Asks `alarm-notify.sh` which methods the user configured. It is slow, so nobody waits for it.
pub fn ask_notification_methods(parts: &mut Parts, scripts: Scripts, told: Arc<OnceLock<String>>) {
    const SCRIPT: &str = "alarm-notify.sh";
    if !scripts.path(SCRIPT).exists() {
        tracing::info!("Alarm notify script {SCRIPT} not found.");
        return;
    }
    parts.task(
        Step::MainThreads,
        "notification methods",
        |stopping| async move {
            let answer = scripts.ask(SCRIPT, Some("dump_methods"), METHODS_TIMEOUT);
            tokio::select! {
                () = stopping.cancelled() => {}
                Some(output) = answer => {
                    let text = String::from_utf8_lossy(&output);
                    // nobody else sets it
                    let _ = told.set(text.lines().collect::<Vec<_>>().join("|"));
                }
                else => {}
            }
        },
    );
}

/// Serves the sockets.
pub async fn start(parts: &mut Parts, bound: Bound, needs: Needs) {
    let Bound { server, front } = bound;
    let promql = promql(&needs);
    let api = promql.clone();
    parts.on_stop_blocking(Step::RefuseWork, "PromQL", move || {
        api.operations().shutdown(PROMQL_PATIENCE);
    });
    let runtime = Handle::current();
    let made = tokio::task::spawn_blocking(move || {
        // it is the only one that sets it
        let _ = front.web.set(site(needs, &promql, runtime));
    });
    if made.await.is_err() {
        nd_log::fatal!("the web server panicked");
    }
    let Some(server) = server else {
        return;
    };
    parts.task(
        Step::ExportersHealthWeb,
        "web server",
        |stopping| async move {
            let running = server.run(stopping.cancelled_owned()).await;
            if running > 0 {
                tracing::warn!("WEB: {running} requests did not end in time and still run");
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_smoothing_window_that_smooths_nothing_is_replaced() {
        let config = Config::new();
        config.set("web", "ses max tg_des_window", "1");
        config.set("web", "des max tg_des_window", "40");
        let read = smoothing(&config);
        assert_eq!((read.ses_max_window, read.des_max_window), (15, 40));
        assert_eq!(config.get("web", "ses max tg_des_window", "?"), "15");
    }
}
