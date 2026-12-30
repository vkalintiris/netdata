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
    ChartsV1, ClaimEndpoint, ConfigEndpoint, ContextV1, CountedAllMetrics, Data, Describe,
    FunctionCalls, FunctionEndpoint, FunctionsEndpoint, FunctionsV1, HealthFacts, InfoV1, Manage,
    ManagementKey, Me, MetricWeights, MlInfo, ModelAlerts, ProgressEndpoint, RegistryEndpoint,
    RuleAnswers, Scrapes, Settings as SettingsFile, StreamInfo, WeightsShape, What,
    register_api_calls,
};
use nd_api::selection::QueryData;
use nd_api::{
    ApiError, BearerTokens, Call, Control, Endpoint, QueryCounter, QuerySource, Reply, Router,
    Site, Transactions,
};
use nd_cloud_nodes::Serve;
use nd_config::Config;
use nd_exporting::{AllMetrics, ModelSource};
use nd_http::{
    Bearer, Completed, Handler, Lane, Limits, Load, Protocol, Request, Response, Server,
    ServerError, Session, StaticFiles, StreamReply,
};
use nd_mcp::PreviewKey;
use nd_promql::Api;
use nd_promql_store::{Contexts as PromqlContexts, Samples};
use nd_pulse::Counters;
use nd_query::Smoothing;
use nd_registry::Registry;
use nd_status_file::ExitReason;
use nd_system_info::SystemField;
use tokio::runtime::Handle;

use self::facts::{Facts, Nodes};
use super::alerts::Rules;
use super::model::functions_of;
use super::streaming::Streaming;
use super::{exporting, ml};
use crate::boot::Agent;
use crate::frame::Parts;
use crate::scripts::Scripts;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::tools;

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

/// The handler that the server and Cloud have from the beginning, as the sockets open before the change of user.
#[derive(Default)]
pub struct Front {
    /// Empty while the daemon starts: then the answer to all is 503. [`start`] fills it when the parts are ready.
    web: OnceLock<Web>,
    /// For the charts of the daemon.
    counters: Arc<Counters>,
}

impl Front {
    pub fn counters(&self) -> &Arc<Counters> {
        &self.counters
    }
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
        match self.web.get() {
            Some(web) => web.streaming.receivers().accept(request),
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
        self.counters
            .request_completed(done.prepare + done.send, done.size, done.sent);
        self.counters.web_bytes(done.received, done.wire);
        log_access(request, done);
    }

    fn connected(&self) {
        self.counters.client_connected();
    }

    fn disconnected(&self) {
        self.counters.client_disconnected();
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

fn promql(agent: &Agent) -> Promql {
    let settings = &agent.settings;
    let options = nd_promql::Settings::from_config(&settings.config, settings.facts.stream_parent);
    let samples = Samples::new(agent.hosts.clone(), agent.storage.engine.clone());
    let contexts = PromqlContexts::new(agent.hosts.clone(), agent.contexts.clone());
    Arc::new(Api::new(contexts, samples, options))
}

/// Data, weights and badges of queries, and the latest values for scrapers.
fn metric_values(
    router: Router,
    data: &Arc<QueryData>,
    transactions: &Arc<Transactions>,
    running: &Arc<AtomicUsize>,
    all_metrics: AllMetricsEndpoint<ModelSource>,
    scrapes: Arc<dyn Scrapes>,
) -> Router {
    let samples = || Querying {
        handler: Data(data.clone()),
        running: running.clone(),
    };
    let weights = |shape| Querying {
        handler: MetricWeights {
            data: data.clone(),
            shape,
            transactions: transactions.clone(),
        },
        running: running.clone(),
    };
    router
        .on(Endpoint::DataV1, samples())
        .on(Endpoint::Data, samples())
        .on(Endpoint::WeightsV1, weights(WeightsShape::Contexts))
        .on(
            Endpoint::MetricCorrelations,
            weights(WeightsShape::Correlations),
        )
        .on(Endpoint::Weights, weights(WeightsShape::Multinode))
        .on(Endpoint::Badge, Badge(data.clone()))
        .on(
            Endpoint::AllMetrics,
            CountedAllMetrics {
                metrics: all_metrics,
                scrapes,
            },
        )
}

/// What there is to query: contexts and charts.
fn catalogue(router: Router, view: &Arc<AgentView>, facts: &Arc<Facts>) -> Router {
    let describe = |what| Describe {
        what,
        view: view.clone(),
    };
    let context = |single| ContextV1 {
        view: view.clone(),
        daemon: facts.clone(),
        single,
    };
    router
        .on(Endpoint::Contexts, describe(What::Contexts))
        .on(Endpoint::Search, describe(What::Search))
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
}

/// The agent, its nodes and how their samples come.
fn nodes_and_agent(
    router: Router,
    view: &Arc<AgentView>,
    facts: &Arc<Facts>,
    streaming: &Arc<Streaming>,
) -> Router {
    let nodes = &facts.nodes;
    let describe = |what| Describe {
        what,
        view: view.clone(),
    };
    router
        .on(Endpoint::Info, describe(What::Info))
        .on(
            Endpoint::InfoV1,
            InfoV1 {
                view: view.clone(),
                daemon: facts.clone(),
            },
        )
        .on(Endpoint::Versions, describe(What::Versions))
        .on(Endpoint::Nodes, describe(What::Nodes))
        .on(Endpoint::NodeInstances, describe(What::NodeInstances))
        .on(Endpoint::StreamPath, describe(What::StreamPath))
        .on(
            Endpoint::StreamInfo,
            StreamInfo {
                hosts: nodes.clone(),
                streams: streaming.clone(),
            },
        )
        .on(Endpoint::MlInfo, MlInfo(nodes.clone()))
}

/// Functions and what is made of them: configuration, progress, and the table of the requests to this API.
fn function_calls(
    router: Router,
    calls: &FunctionCalls,
    view: &Arc<AgentView>,
    nodes: &Arc<Nodes>,
) -> Router {
    if let Some(localhost) = view.hosts.localhost()
        && let Some(own) = functions_of(&localhost)
    {
        let hostname = localhost.info().hostname.to_string();
        register_api_calls(&own, hostname, calls.transactions.clone());
    }
    let functions = calls.functions.clone();
    router
        .on(Endpoint::Function, FunctionEndpoint(calls.clone()))
        .on(Endpoint::FunctionsV1, FunctionsV1(nodes.clone()))
        .on(
            Endpoint::Functions,
            FunctionsEndpoint::new(view.clone(), nodes.clone()),
        )
        .on(Endpoint::Config, ConfigEndpoint(calls.clone()))
        .on(
            Endpoint::Progress,
            ProgressEndpoint {
                transactions: calls.transactions.clone(),
                ask_function: Box::new(move |transaction| {
                    functions.request_progress(transaction);
                }),
            },
        )
}

/// Alerts, their rules, and the commands that silence them.
fn alerting(
    router: Router,
    alerts: Arc<HealthFacts>,
    view: &Arc<AgentView>,
    rules: Arc<Rules>,
    settings: &Settings,
) -> Router {
    let key = settings.config.get_filename(
        "registry",
        "netdata management api key file",
        &settings.directories.lib.join("netdata.api.key"),
    );
    let rules: Arc<dyn RuleAnswers> = rules;
    router.alerts(&alerts.health, view).alert_rules(&rules).on(
        Endpoint::Manage,
        Manage {
            key: ManagementKey::open(&key),
            health: alerts,
        },
    )
}

/// The connection to Cloud, claiming, and the bearer tokens that Cloud gets for its users.
fn cloud_access(
    router: Router,
    calls: &FunctionCalls,
    view: &Arc<AgentView>,
    facts: &Arc<Facts>,
    tokens: &Arc<BearerTokens>,
    cloud: nd_cloud::Cloud,
) -> Router {
    let nodes = &facts.nodes;
    let localhost = view.hosts.localhost();
    let docker = localhost
        .as_ref()
        .is_some_and(|host| host.info().system.get(SystemField::Container) == Some("docker"));
    let get_token = BearerGetToken {
        cloud: view.cloud.clone(),
        tokens: tokens.clone(),
        children: Arc::new(calls.clone()),
    };
    // a parent asks by a function, so that the request reaches a child
    if let Some(own) = localhost.and_then(|host| functions_of(&host)) {
        get_token.clone().register(&own, nodes.clone());
    }
    router
        .on(Endpoint::Aclk, Aclk(facts.clone()))
        .on(
            Endpoint::Claim,
            ClaimEndpoint {
                agents: nodes.clone(),
                cloud,
                runtime: calls.runtime.clone(),
                docker,
            },
        )
        .on(
            Endpoint::BearerProtection,
            BearerProtection {
                agents: nodes.clone(),
                cloud: view.cloud.clone(),
                tokens: tokens.clone(),
            },
        )
        .on(Endpoint::BearerGetToken, get_token)
}

/// What the dashboard asks for itself.
fn dashboard(
    router: Router,
    facts: &Arc<Facts>,
    registry: Arc<Registry>,
    tokens: &Arc<BearerTokens>,
    lib: &Path,
) -> Router {
    router
        .on(Endpoint::Me, Me)
        .on(Endpoint::Settings, SettingsFile::new(lib))
        .on(
            Endpoint::Registry,
            RegistryEndpoint {
                registry,
                hosts: facts.nodes.clone(),
                tokens: tokens.clone(),
                facts: facts.clone(),
            },
        )
}

/// Joins the engines to the endpoints of `nd-api`.
fn site(
    agent: &Agent,
    facts: Arc<Facts>,
    counters: Arc<Counters>,
    all_metrics: AllMetricsEndpoint<ModelSource>,
    promql: &Promql,
    runtime: Handle,
) -> Web {
    let Agent {
        settings,
        status,
        hosts,
        contexts,
        streaming,
        health,
        ..
    } = agent;
    let lib = &settings.directories.lib;
    let nodes = facts.nodes.clone();
    let protection = settings.bearer_protection();
    let tokens = Arc::new(BearerTokens::open(lib, agent.guid.uuid, protection));
    let build = tools::describe_build(&settings.config, &settings.facts, &settings.directories);
    let transactions = Transactions::new();
    let alerts = Arc::new(HealthFacts {
        health: health.clone(),
        hosts: hosts.clone(),
    });
    let cloud = &agent.cloud.line;
    let nodes_version = agent.nodes_version.clone();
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
        contexts: contexts.clone(),
        build: Arc::new(build),
        cloud: Arc::new(cloud.clone()),
        bearer: tokens.clone(),
        alerts: alerts.clone(),
        streams: streaming.clone(),
        ml: Arc::new(ml::Facts {
            ml: agent.ml.clone(),
            streaming: streaming.clone(),
            started: agent.started,
        }),
        agent: facts.clone(),
    });
    let calls = FunctionCalls {
        functions: agent.functions.calls.clone(),
        nodes: nodes.clone(),
        runtime,
        transactions: transactions.clone(),
    };
    let costs: Arc<dyn QueryCounter> = Arc::new(Costs(counters));

    let tiers = u32::try_from(agent.storage.tiers.len()).unwrap_or(1);
    let router = Router::new()
        .count_queries(costs.clone())
        .promql(promql, tiers);
    let router = metric_values(
        router,
        &data,
        &transactions,
        &agent.queries,
        all_metrics,
        facts.clone(),
    );
    let router = catalogue(router, &view, &facts);
    let router = nodes_and_agent(router, &view, &facts, streaming);
    let router = function_calls(router, &calls, &view, &nodes);
    let router = cloud_access(router, &calls, &view, &facts, &tokens, cloud.clone());
    let router = alerting(router, alerts, &view, agent.rules.clone(), settings);
    let router = dashboard(router, &facts, agent.registry.clone(), &tokens, lib);

    let preview_key = preview_key(lib, cloud.clone());
    let protected = tokens.clone();
    let mcp = nd_mcp::Server::new(nd_mcp::Deps {
        data,
        view: view.clone(),
        functions: calls,
        alerts: Arc::new(ModelAlerts::new(health, &view)),
        version: crate::built::VERSION.to_owned(),
        preview_key: preview_key.clone(),
        bearer_protected: Box::new(move || protected.is_protected()),
        counter: Some(costs),
    });
    let files = StaticFiles::new(settings.directories.web.clone());
    let (settings, status) = (settings.clone(), status.clone());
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
        streaming: streaming.clone(),
        mcp,
        preview_key,
    }
}

/// Asks `alarm-notify.sh` which methods the user configured. It is slow, so nobody waits for it.
fn ask_notification_methods(parts: &mut Parts, scripts: Scripts, told: Arc<OnceLock<String>>) {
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
pub async fn start(
    parts: &mut Parts,
    agent: &Arc<Agent>,
    bound: Bound,
    exporting: &exporting::Ready,
) {
    let Bound { server, front } = bound;
    let notification_methods = Arc::default();
    ask_notification_methods(
        parts,
        agent.scripts.clone(),
        Arc::clone(&notification_methods),
    );
    let promql = promql(agent);
    let api = promql.clone();
    parts.on_stop_blocking(Step::RefuseWork, "PromQL", move || {
        api.operations().shutdown(PROMQL_PATIENCE);
    });
    let facts = Facts::new(agent, notification_methods, exporting.connectors());
    let prometheus = exporting.config.prometheus.clone();
    let all_metrics = AllMetricsEndpoint {
        metrics: AllMetrics::new(prometheus, &agent.settings.host.access_prefix),
        source: exporting.source.clone(),
    };
    let (agent, runtime) = (agent.clone(), Handle::current());
    let made = tokio::task::spawn_blocking(move || {
        let counters = front.counters.clone();
        let web = site(
            &agent,
            Arc::new(facts),
            counters,
            all_metrics,
            &promql,
            runtime,
        );
        // it is the only one that sets it
        let _ = front.web.set(web);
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

    /// Cloud and children can ask while the daemon starts.
    #[test]
    fn until_the_endpoints_are_there_the_answer_is_503() {
        let front = Front::default();
        let request = Request::default();
        let mut response = Response::default();
        Handler::handle(&front, &request, &mut response);
        assert_eq!(response.code, 503);
        assert!(matches!(
            front.stream(&request),
            StreamReply::Refuse { code: 503, .. }
        ));
        assert!(front.websocket(&request, Protocol::Mcp).is_none());
    }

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
