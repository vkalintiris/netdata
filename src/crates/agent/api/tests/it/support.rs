// SPDX-License-Identifier: GPL-3.0-or-later
//! What several subjects need: requests as the web server makes them, the nodes that a site knows, and the parts of a
//! daemon that a test does not have.

use std::net::SocketAddr;
use std::sync::Arc;

use nd_api::data::AlertInfo;
use nd_api::endpoints::*;
use nd_api::selection::{AlertValue, Health};
use nd_api::*;
use nd_base::Seconds;
use nd_http::{Acl, Auth, Request, Response, Role, StaticFiles};
use nd_model::Chart;
use nd_text::JsonWriter;
use uuid::Uuid;

/// A web server on a port of its own that gives its requests to `handler`, and what stops it.
pub fn web_server<H: nd_http::Handler>(
    runtime: &tokio::runtime::Runtime,
    handler: H,
) -> (SocketAddr, impl FnOnce()) {
    let config = nd_http::Config {
        bind_to: "127.0.0.1:0=dashboard".into(),
        ..nd_http::Config::default()
    };
    let guard = runtime.enter();
    let server = nd_http::Server::bind(config, Arc::new(handler)).unwrap();
    let address = server.listeners()[0].address.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    drop(guard);
    (address, move || {
        stop.send(()).unwrap();
        runtime.block_on(served).unwrap();
    })
}

/// The machine GUID of the host that [`agent`] makes.
pub const AGENT: Uuid = Uuid::from_u128(0xe391e888_05c2_4aac_87f4_3ac26686f301);

pub fn node(machine_guid: Uuid, hostname: &str, local: bool) -> Arc<Host> {
    Arc::new(Host {
        machine_guid,
        node_id: None,
        hostname: hostname.into(),
        local,
    })
}

pub fn agent() -> Arc<Host> {
    node(AGENT, "fxhost", true)
}

/// A list of nodes, the agent first.
pub struct Nodes(pub Vec<Arc<Host>>);

impl Nodes {
    fn find(&self, is: impl Fn(&Host) -> bool) -> Option<Arc<Host>> {
        self.0.iter().find(|h| is(h)).cloned()
    }
}

impl Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        self.0.first().cloned().unwrap_or_default()
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        self.find(|h| h.machine_guid.to_string() == guid)
    }
    fn by_node_id(&self, id: &str) -> Option<Arc<Host>> {
        self.find(|h| h.node_id.is_some_and(|own| own.to_string() == id))
    }
    fn by_hostname(&self, name: &str) -> Option<Arc<Host>> {
        self.find(|h| h.hostname == name)
    }
    fn all(&self) -> Vec<Arc<Host>> {
        self.0.clone()
    }
}

/// The nodes of the model, as the site finds them.
pub struct ModelNodes(pub Arc<nd_model::Hosts>);

impl ModelNodes {
    fn known(host: &Arc<nd_model::Host>) -> Arc<Host> {
        Arc::new(Host {
            machine_guid: host.machine_guid,
            node_id: host.node_id.load_full().map(|id| *id),
            hostname: host.info().hostname.to_string(),
            local: host.is_localhost,
        })
    }
}

impl Hosts for ModelNodes {
    fn localhost(&self) -> Arc<Host> {
        self.0
            .localhost()
            .map(|h| Self::known(&h))
            .unwrap_or_default()
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        let guid = guid.parse().ok()?;
        self.0.by_guid(&guid).map(|h| Self::known(&h))
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, name: &str) -> Option<Arc<Host>> {
        self.0.by_hostname(name).map(|h| Self::known(&h))
    }
    fn all(&self) -> Vec<Arc<Host>> {
        self.0.all().iter().map(Self::known).collect()
    }
}

/// A site with these nodes and endpoints, and nothing else.
pub fn site(hosts: impl Hosts + 'static, router: Router) -> Site {
    Site {
        hosts: Arc::new(hosts),
        router,
        transactions: Transactions::new(),
        netdata_conf: Box::new(Vec::new),
        mcp: None,
        stopping: Box::new(|| false),
    }
}

/// A request for `url` from a port with every feature, as it was received: nothing is decoded, and nobody is signed in.
pub fn request(url: &str) -> Request {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut req = Request::default();
    req.path = path.into();
    if !query.is_empty() {
        req.query = format!("?{query}");
    }
    req.url_as_received = url.into();
    req.acl = Acl::ALL_FEATURES | Acl::API;
    req.transaction = Uuid::new_v4();
    req
}

/// [`request`] of an anonymous visitor.
pub fn anonymous(url: &str) -> Request {
    let mut req = request(url);
    req.auth = Auth {
        access: access::ANONYMOUS_DATA,
        role: Role::Any,
        ..Auth::default()
    };
    req
}

/// The query as the web server hands it to the endpoints: `%XX` decoded.
pub fn decoded(query: &str) -> String {
    let mut out = String::new();
    let mut rest = query;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let byte = u8::from_str_radix(&rest[at + 1..at + 3], 16).unwrap();
        out.push(char::from(byte));
        rest = &rest[at + 3..];
    }
    out + rest
}

pub fn send(site: &Site, req: &Request) -> Response {
    let mut resp = Response::default();
    site.serve(&StaticFiles::new("/nonexistent"), req, &mut resp);
    resp
}

pub fn text(resp: &Response) -> &str {
    std::str::from_utf8(&resp.body).unwrap()
}

/// The parts of a daemon that a test does not have: not claimed, no alerts, no streaming, no machine learning, no
/// functions of the daemon's own.
pub struct Quiet {
    /// When the agent says that it started.
    pub started: Seconds,
}

impl Health for Quiet {
    fn alerts(&self, _: &Arc<Chart>) -> Vec<AlertInfo> {
        Vec::new()
    }
    fn alert(&self, _: &Arc<Chart>, _: &str) -> Option<AlertValue> {
        None
    }
    fn versions(&self) -> (u64, u64) {
        (0, 0)
    }
}

impl AlertFacts for Quiet {
    fn health(&self, _: &Arc<nd_model::Host>) -> HealthState {
        HealthState::Disabled
    }
    fn versions(&self, _: &Arc<nd_model::Host>) -> (u64, u64) {
        (0, 0)
    }
    fn write_chart_alarms(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
}

impl Cloud for Quiet {
    fn claim_id(&self) -> Option<Uuid> {
        None
    }
    fn is_claim_id_of_any(&self, _: Uuid) -> bool {
        false
    }
    fn write_status(&self, json: &mut JsonWriter, _: i64) {
        json.member_add_object("cloud");
        json.object_close();
    }
}

impl StreamFacts for Quiet {
    fn source(&self, _: &Arc<nd_model::Host>) -> Option<Link> {
        None
    }
    fn offline_reason(&self, _: &Arc<nd_model::Host>) -> Option<&'static str> {
        None
    }
    fn sender(&self, _: &Arc<nd_model::Host>) -> Option<Sender> {
        None
    }
    fn write_parents(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_path(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl MlFacts for Quiet {
    fn state(&self, _: &Arc<nd_model::Host>) -> MlState {
        MlState {
            status: "disabled",
            kind: "disabled",
        }
    }
    fn metrics(&self, _: &Arc<nd_model::Host>) -> Option<MlMetrics> {
        None
    }
    fn write_info(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl AgentFacts for Quiet {
    fn started(&self) -> Seconds {
        self.started
    }
    fn nodes_version(&self) -> u64 {
        1
    }
    fn write_functions(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_chart_functions(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
    fn dyncfg_available(&self, _: &Arc<nd_model::Host>) -> bool {
        false
    }
}

impl DaemonFacts for Quiet {
    fn ready(&self) -> bool {
        true
    }
    fn release_channel(&self) -> &str {
        "nightly"
    }
    fn custom_info(&self) -> &str {
        ""
    }
    fn claim_id(&self, _: &Arc<nd_model::Host>) -> Option<Uuid> {
        None
    }
    fn claimed(&self) -> bool {
        false
    }
    fn cloud_online(&self) -> bool {
        false
    }
    fn cloud_state(&self) -> String {
        "{}".into()
    }
    fn disk_quota_mb(&self) -> u64 {
        0
    }
    fn page_cache_mb(&self) -> u64 {
        0
    }
    fn web_enabled(&self) -> bool {
        true
    }
    fn stream_enabled(&self) -> bool {
        false
    }
    fn stream_compression(&self, _: &Arc<nd_model::Host>) -> bool {
        false
    }
    fn notification_methods(&self) -> Option<String> {
        None
    }
    fn exporting_enabled(&self) -> bool {
        false
    }
    fn exporting_connectors(&self) -> String {
        String::new()
    }
    fn prometheus_hits(&self) -> u64 {
        0
    }
    fn shell_hits(&self) -> u64 {
        0
    }
    fn json_hits(&self) -> u64 {
        0
    }
    fn dashboard_hits(&self) -> u64 {
        0
    }
}
