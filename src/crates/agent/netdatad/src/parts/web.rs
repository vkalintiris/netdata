// SPDX-License-Identifier: GPL-3.0-or-later
//! The web server with the API, the dashboard and `/netdata.conf`.
//!
//! - Needs: `[web]`, and for each endpoint the part that answers it.
//! - Gives: the port. Children, dashboards, Cloud and MCP clients come through it.
//! - Start: twice. The sockets are opened by [`Bound::open`] before the change of user; what connects then waits in the
//!   queue of the kernel. [`start`] serves them, after all that endpoints need. Stop: [`Step::ExportersHealthWeb`],
//!   which closes the sockets, ends the WebSocket sessions and lets running requests finish.
//! - To join: each part adds its endpoints with [`Router::on`] in [`start`], and implements the small trait that the
//!   endpoint names. `Claim`, `BearerProtection` and `BearerGetToken` need Cloud, `StreamInfo` streaming, `Badge` and the
//!   data endpoints queries, `Manage` health. `Localhost` becomes an adapter of `nd_model::Hosts`, and `Facts` one of
//!   Cloud. The handler gets `stream()` from streaming, and `websocket()` from the dashboard and MCP. An endpoint that is
//!   not in the router answers 503 or 404 by itself, see `nd-api`.

use std::sync::{Arc, OnceLock};

use nd_api::endpoints::{
    Me, ProgressEndpoint, RegistryEndpoint, RegistryFacts, Settings as SettingsFile,
};
use nd_api::{BearerTokens, Endpoint, Host, Hosts, Router, Site, Transactions};
use nd_functions::Functions;
use nd_http::{Bearer, Completed, Handler, Request, Response, Server, ServerError, StaticFiles};
use nd_registry::Registry;
use nd_status_file::ExitReason;
use uuid::Uuid;

use crate::frame::Parts;
use crate::settings::Settings;
use crate::shutdown::Step;
use crate::status::StatusFile;

/// The hosts of the API while there is only the agent itself.
struct Localhost(Arc<Host>);

impl Localhost {
    fn when(&self, it_is: bool) -> Option<Arc<Host>> {
        it_is.then(|| self.0.clone())
    }
}

impl Hosts for Localhost {
    fn localhost(&self) -> Arc<Host> {
        self.0.clone()
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        self.when(self.0.machine_guid.to_string() == guid)
    }
    fn by_node_id(&self, node_id: &str) -> Option<Arc<Host>> {
        self.when(self.0.node_id.is_some_and(|own| own.to_string() == node_id))
    }
    fn by_hostname(&self, hostname: &str) -> Option<Arc<Host>> {
        self.when(self.0.hostname == hostname)
    }
    fn all(&self) -> Vec<Arc<Host>> {
        vec![self.0.clone()]
    }
}

/// What the registry tells the dashboard, for an agent without Cloud.
struct Facts {
    cloud_url: String,
    anonymous_statistics: bool,
}

impl RegistryFacts for Facts {
    fn claim_id(&self, _: &Host) -> Option<String> {
        None
    }
    fn cloud_status(&self) -> &'static str {
        "available"
    }
    fn cloud_url(&self) -> String {
        self.cloud_url.clone()
    }
    fn anonymous_statistics(&self) -> bool {
        self.anonymous_statistics
    }
}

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
}

fn site(needs: Needs) -> Web {
    let Needs {
        settings,
        guid,
        status,
        functions,
        registry,
    } = needs;
    let lib = &settings.directories.lib;
    let hosts = Arc::new(Localhost(Arc::new(Host {
        machine_guid: guid,
        node_id: None,
        hostname: settings.registry_hostname(),
        local: true,
    })));
    let tokens = Arc::new(BearerTokens::open(lib, guid, settings.bearer_protection()));
    let transactions = Transactions::new();
    let facts = Arc::new(Facts {
        cloud_url: settings.cloud_url.clone(),
        anonymous_statistics: settings.telemetry(),
    });
    let router = Router::new()
        .on(Endpoint::Me, Me)
        .on(Endpoint::Settings, SettingsFile::new(lib))
        .on(
            Endpoint::Progress,
            ProgressEndpoint {
                transactions: transactions.clone(),
                ask_function: Box::new(move |transaction| {
                    functions.request_progress(transaction);
                }),
            },
        )
        .on(
            Endpoint::Registry,
            RegistryEndpoint {
                registry,
                hosts: hosts.clone(),
                tokens: tokens.clone(),
                facts,
            },
        );
    let files = StaticFiles::new(settings.directories.web.clone());
    Web {
        site: Site {
            hosts,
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

/// Serves the sockets.
pub async fn start(parts: &mut Parts, bound: Bound, needs: Needs) {
    let Bound { server, front } = bound;
    let made = tokio::task::spawn_blocking(move || {
        // it is the only one that sets it
        let _ = front.0.set(site(needs));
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
