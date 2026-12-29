// SPDX-License-Identifier: GPL-3.0-or-later
//! From a path to its handler: the one place that checks access and turns errors into answers.

use std::collections::HashMap;
use std::sync::Arc;

use nd_base::Seconds;
use nd_http::route::{self, ApiVersion, McpTransport, Target};
use nd_http::{Acl, Auth, Lane, Later, Request, Response, access, html_escape};

use crate::call::{Call, Caller, Control, Handler};
use crate::error::ApiError;
use crate::host::{Host, Hosts};
use crate::params::Params;
use crate::queries::QueryCounter;
use crate::table::{self, Endpoint, Rule};
use crate::transactions::{Transactions, now};

/// Whether a client may use an endpoint. Callers that have no path use it with the rule of [`table::of`].
pub fn authorize(rule: &Rule, acl: Acl, auth: &Auth) -> Result<(), ApiError> {
    if !acl.contains(rule.acl) {
        return Err(ApiError::DeniedByAcl);
    }
    if !auth.permits(rule.access) {
        return Err(ApiError::NotPermitted {
            signed_in: auth.permits(access::SIGNED_ID),
        });
    }
    Ok(())
}

/// The handlers of the endpoints. An endpoint without one does not exist for clients.
#[derive(Default)]
pub struct Router {
    handlers: HashMap<Endpoint, Arc<dyn Handler>>,
    counter: Option<Arc<dyn QueryCounter>>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    /// Serves `endpoint`, under every path it has. A second handler replaces the first.
    pub fn on(mut self, endpoint: Endpoint, handler: impl Handler) -> Self {
        self.handlers.insert(endpoint, Arc::new(handler));
        self
    }

    /// Tells `counter` what the queries cost.
    pub fn count_queries(mut self, counter: Arc<dyn QueryCounter>) -> Self {
        self.counter = Some(counter);
        self
    }

    /// The endpoints that nothing serves.
    pub fn missing(&self) -> impl Iterator<Item = Endpoint> + '_ {
        Endpoint::ALL
            .into_iter()
            .filter(|e| !self.handlers.contains_key(e))
    }

    /// Answers `/api/vN/<path>` about `host`.
    pub fn serve(
        &self,
        version: ApiVersion,
        host: &Arc<Host>,
        path: Option<&str>,
        req: &Request,
        control: Control<'_>,
        resp: &mut Response,
    ) {
        match self.find_and_run(version, host, path.unwrap_or_default(), req, control) {
            Ok(reply) => reply.write(resp),
            Err(error) => error.write(resp),
        }
    }

    fn find_and_run(
        &self,
        version: ApiVersion,
        host: &Arc<Host>,
        path: &str,
        req: &Request,
        control: Control<'_>,
    ) -> Result<crate::Reply, ApiError> {
        if path.is_empty() {
            return Err(ApiError::bad_request("Which API command?"));
        }
        let found = table::find(version, path).and_then(|(route, subpath)| {
            Some((route, subpath, self.handlers.get(&route.endpoint)?))
        });
        let Some((route, subpath, handler)) = found else {
            let path = html_escape(path);
            return Err(ApiError::not_found(format!(
                "Unsupported API command: {path}"
            )));
        };
        if subpath.is_some() && !route.subpaths {
            return Err(ApiError::bad_request(format!(
                "API command '{}' does not support subpaths.",
                route.path
            )));
        }
        authorize(&route.rule, req.acl, &req.auth)?;
        // it may have waited too long already, and what it changes nobody would learn
        control.check()?;
        let now = (now() / 1_000_000) as Seconds;
        let params = Params::new(&req.query);
        if let Some(name) = params.too_long() {
            let name = html_escape(name);
            return Err(ApiError::bad_request(format!(
                "The parameter '{name}' has too many words."
            )));
        }
        let mut caller = Caller::new(version, host.clone(), req, control, now);
        caller.can_wait = req.can_wait();
        caller.counter = self.counter.as_deref();
        handler.handle(&Call {
            caller,
            params,
            subpath: subpath.unwrap_or_default(),
            request: req,
        })
    }
}

/// Serves `/mcp` and `/sse`.
pub trait Mcp: Send + Sync + 'static {
    fn serve(&self, host: &Arc<Host>, transport: McpTransport, req: &Request, resp: &mut Response);
}

/// Everything behind the paths of the web server.
pub struct Site {
    pub hosts: Arc<dyn Hosts>,
    pub router: Router,
    pub transactions: Arc<Transactions>,
    /// Makes the text of `/netdata.conf`.
    pub netdata_conf: Box<dyn Fn() -> Vec<u8> + Send + Sync>,
    pub mcp: Option<Arc<dyn Mcp>>,
    /// The agent is shutting down.
    pub stopping: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Site {
    /// Which threads of the web server a request is for: what `nd_http::Handler::lane` asks.
    pub fn lane(&self, req: &Request) -> Lane {
        match route::target(req) {
            Target::Api(version, path) => {
                table::find(version, path).map_or(Lane::Light, |(route, _)| route.endpoint.lane())
            }
            Target::Mcp => Lane::Heavy,
            Target::Other => Lane::Light,
        }
    }

    /// Answers a request that came to a socket.
    pub fn serve(&self, files: &nd_http::StaticFiles, req: &Request, resp: &mut Response) {
        let gone = || req.cancelled();
        let control = Control {
            deadline: None,
            gone: Some(&gone),
        };
        route::dispatch(
            &Visit {
                site: self,
                control,
            },
            files,
            req,
            resp,
        );
    }

    /// Answers a request that came over the connection to Cloud, which knows its deadline and may cancel it.
    pub fn serve_cloud(&self, req: &Request, control: Control<'_>, resp: &mut Response) {
        route::dispatch_cloud(
            &Visit {
                site: self,
                control,
            },
            req,
            resp,
        );
    }
}

/// One request to a site.
struct Visit<'a> {
    site: &'a Site,
    control: Control<'a>,
}

impl route::Api for Visit<'_> {
    type Host = Arc<Host>;

    fn localhost(&self) -> Arc<Host> {
        self.site.hosts.localhost()
    }

    fn is_localhost(&self, host: &Arc<Host>) -> bool {
        host.local
    }

    fn host_by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        self.site.hosts.by_guid(guid)
    }

    fn host_by_node_id(&self, node_id: &str) -> Option<Arc<Host>> {
        self.site.hosts.by_node_id(node_id)
    }

    fn host_by_hostname(&self, hostname: &str) -> Option<Arc<Host>> {
        self.site.hosts.by_hostname(hostname)
    }

    fn api(
        &self,
        host: &Arc<Host>,
        version: ApiVersion,
        path: Option<&str>,
        req: &Request,
        resp: &mut Response,
    ) {
        let mut running = self.site.transactions.start(req);
        let router = &self.site.router;
        router.serve(version, host, path, req, self.control, resp);
        if let Some(later) = resp.later.take() {
            // when it is dropped before it is there, the client has left
            running.code = 499;
            resp.later = Some(Later::new(async move {
                // all of it, or the block would take copies of its fields
                let mut running = running;
                let resp = later.await;
                (running.code, running.size) = (resp.code, resp.body.len());
                resp
            }));
            return;
        }
        (running.code, running.size) = (resp.code, resp.body.len());
    }

    fn netdata_conf(&self, _: &Request, resp: &mut Response) {
        resp.body = (self.site.netdata_conf)();
    }

    fn mcp(&self, host: &Arc<Host>, transport: McpTransport, req: &Request, resp: &mut Response) {
        match &self.site.mcp {
            Some(mcp) => mcp.serve(host, transport, req, resp),
            None => ApiError::unavailable().write(resp),
        }
    }

    fn stopping(&self) -> bool {
        (self.site.stopping)()
    }
}
