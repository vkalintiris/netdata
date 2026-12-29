// SPDX-License-Identifier: GPL-3.0-or-later
//! The web server with the API, the dashboard and `/netdata.conf`.
//!
//! - Needs: `[web]`, and for each endpoint the part that answers it.
//! - Gives: the port. Children, dashboards, Cloud and MCP clients come through it.
//! - Start: twice. The sockets are opened by [`Bound::open`] before the change of user; what connects then waits in the
//!   queue of the kernel. [`start`] serves them, after all that endpoints need. Stop: [`Step::ExportersHealthWeb`],
//!   which closes the sockets, ends the WebSocket sessions and lets running requests finish.
//! - To join: `Claim`, `Aclk`, `BearerProtection` and `BearerGetToken` need Cloud, `StreamInfo` streaming, `MlInfo` machine
//!   learning, and `Manage` with all of alerts health. [`facts`] says what of these the other endpoints ask, until they are
//!   there. The handler gets `stream()` from streaming, and `websocket()` from the dashboard and MCP. An endpoint that is
//!   not in the router answers 503 or 404 by itself, see `nd-api`.

mod facts;

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use nd_api::endpoints::{
    AgentView, AllMetricsEndpoint, Badge, ChartV1, ChartsV1, ConfigEndpoint, ContextV1, Data,
    Describe, FunctionCalls, FunctionEndpoint, FunctionsEndpoint, FunctionsV1, InfoV1, Me,
    MetricWeights, ProgressEndpoint, RegistryEndpoint, Settings as SettingsFile, WeightsShape,
    What, register_api_calls,
};
use nd_api::selection::QueryData;
use nd_api::{ApiError, BearerTokens, Call, Control, Endpoint, Reply, Router, Site, Transactions};
use nd_config::Config;
use nd_exporting::{AllMetrics, ModelSource};
use nd_functions::Functions;
use nd_http::{Bearer, Completed, Handler, Request, Response, Server, ServerError, StaticFiles};
use nd_model::Hosts;
use nd_promql::Api;
use nd_promql_store::{Contexts as PromqlContexts, Samples};
use nd_query::Smoothing;
use nd_registry::Registry;
use nd_status_file::ExitReason;
use nd_system_info::BuildInfo;
use tokio::runtime::Handle;
use uuid::Uuid;

pub use self::facts::Known;
use self::facts::{Facts, Nodes};
use super::contexts::Contexts;
use super::model::functions_of;
use super::storage;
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
}

/// The handler that the server has from the beginning. It is filled when the parts are ready.
#[derive(Default)]
struct Front(OnceLock<Web>);

impl Handler for Front {
    fn handle(&self, request: &Request, response: &mut Response) {
        match self.0.get() {
            Some(web) => web.site.serve(&web.files, request, response),
            None => response.code = 503,
        }
    }

    /// Cloud gets the API only, no files. The deadline and the cancellation of a request are with the connection to Cloud,
    /// which calls [`Site::serve_cloud`] with them itself; what comes this way ends when the request says so.
    fn handle_cloud(&self, request: &Request, response: &mut Response) {
        match self.0.get() {
            Some(web) => {
                let gone = || request.cancelled();
                let control = Control {
                    deadline: None,
                    gone: Some(&gone),
                };
                web.site.serve_cloud(request, control, response);
            }
            None => response.code = 503,
        }
    }

    fn bearer(&self, token: &str) -> Bearer {
        self.0
            .get()
            .map_or(Bearer::Unknown, |web| web.tokens.lookup(token))
    }

    fn bearer_protected(&self) -> bool {
        self.0.get().is_some_and(|web| web.tokens.is_protected())
    }

    fn completed(&self, request: &Request, done: &Completed) {
        if let Some(web) = self.0.get() {
            web.site.transactions.sent(request.transaction, done.sent);
        }
        log_access(request, done);
    }
}

/// A line of access.log.
fn log_access(request: &Request, done: &Completed) {
    let user = &request.auth;
    let us = |d: std::time::Duration| u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
    let url = String::from_utf8_lossy(&request.url_as_received);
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
pub struct Bound {
    server: Server,
    front: Arc<Front>,
}

impl Bound {
    pub fn open(config: nd_http::Config) -> Result<Self, ServerError> {
        let front = Arc::new(Front::default());
        Ok(Self {
            server: Server::bind(config, front.clone())?,
            front,
        })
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

/// `[prometheus:exporter]` of exporting.conf, that of the user or else the stock one.
fn all_metrics(settings: &Settings) -> AllMetrics {
    let config = Config::new();
    let dirs = &settings.directories;
    if !config.load(&dirs.config.join("exporting.conf"), false) {
        config.load(&dirs.stock_config.join("exporting.conf"), false);
    }
    let sections: Vec<nd_exporting::Section> = config
        .section_names()
        .into_iter()
        .map(|name| nd_exporting::Section {
            options: config.read_section(&name),
            name,
        })
        .collect();
    let exporting = nd_exporting::Config::from_sections(&sections, &settings.host.hostname);
    let prefix = settings.config.get("global", "host access prefix", "");
    AllMetrics::new(exporting.prometheus, prefix)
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

fn promql(needs: &Needs) -> Option<Promql> {
    let settings = &needs.settings;
    let options = nd_promql::Settings::from_config(&settings.config, settings.facts.stream_parent);
    let samples = Samples::new(needs.hosts.clone(), needs.storage.engine.clone()?);
    let contexts = PromqlContexts::new(needs.hosts.clone(), needs.contexts.clone());
    Some(Arc::new(Api::new(contexts, samples, options)))
}

fn site(needs: Needs, promql: Option<&Promql>, runtime: Handle) -> Web {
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
        known,
    } = needs;
    let lib = &settings.directories.lib;
    let nodes = known.nodes.clone();
    let tokens = Arc::new(BearerTokens::open(lib, guid, settings.bearer_protection()));
    let transactions = Transactions::new();
    let facts = Arc::new(Facts::new(&settings, known));
    let nodes_version = facts.nodes_version.clone();
    let data = Arc::new(QueryData {
        hosts: hosts.clone(),
        contexts: contexts.clone(),
        agents: nodes.clone(),
        health: facts.clone(),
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
        cloud: facts.clone(),
        bearer: tokens.clone(),
        alerts: facts.clone(),
        streams: facts.clone(),
        ml: facts.clone(),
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
    let weights = |shape| MetricWeights {
        data: data.clone(),
        shape,
        transactions: transactions.clone(),
    };
    let calls = || FunctionCalls {
        functions: functions.clone(),
        nodes: nodes.clone(),
        runtime: runtime.clone(),
        transactions: transactions.clone(),
    };
    if let Some(localhost) = hosts.localhost()
        && let Some(own) = functions_of(&localhost)
    {
        let hostname = localhost.info().hostname.to_string();
        register_api_calls(&own, hostname, transactions.clone());
    }

    let mut router = Router::new()
        .on(Endpoint::Me, Me)
        .on(Endpoint::Settings, SettingsFile::new(lib))
        .on(Endpoint::DataV1, Data(data.clone()))
        .on(Endpoint::Data, Data(data.clone()))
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
                metrics: AllMetricsEndpoint {
                    metrics: all_metrics(&settings),
                    source: Arc::new(ModelSource::new(hosts.clone(), Arc::new(|_| Vec::new()))),
                },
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
    router = router.on(
        Endpoint::Progress,
        ProgressEndpoint {
            transactions: transactions.clone(),
            ask_function: Box::new(move |transaction| {
                functions.request_progress(transaction);
            }),
        },
    );
    if let Some(api) = promql {
        router = router.promql(api, u32::try_from(storage.tiers.len()).unwrap_or(1));
    }
    let files = StaticFiles::new(settings.directories.web.clone());
    Web {
        site: Site {
            hosts: nodes,
            router,
            transactions,
            netdata_conf: Box::new(move || settings.generated().into_bytes()),
            mcp: None,
            stopping: Box::new(move || status.exit.get() != ExitReason::NONE),
        },
        files,
        tokens,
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
    if let Some(api) = promql.clone() {
        parts.on_stop_blocking(Step::RefuseWork, "PromQL", move || {
            api.operations().shutdown(PROMQL_PATIENCE);
        });
    }
    let runtime = Handle::current();
    let made = tokio::task::spawn_blocking(move || {
        // it is the only one that sets it
        let _ = front.0.set(site(needs, promql.as_ref(), runtime));
    });
    if made.await.is_err() {
        nd_log::fatal!("the web server panicked");
    }
    parts.task(
        Step::ExportersHealthWeb,
        "web server",
        |stopping| async move {
            server.run(stopping.cancelled_owned()).await;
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
