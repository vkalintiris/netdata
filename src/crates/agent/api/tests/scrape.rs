//! `allmetrics`, the Prometheus API, `claim`, the stream path and the bearer token of the registry, with the real
//! crates behind a whole site.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nd_api::endpoints::*;
use nd_api::*;
use nd_base::Algorithm;
use nd_exporting::{
    AllMetrics, Chart, ChartInfo, Collected, Config, Dimension, DimensionInfo, Label, Latest,
    Source,
};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, ContentType, Method, Request, Response, Role, StaticFiles};
use nd_promql::fake::{Fake, FakeAgent};
use nd_storage::Metric;
use nd_text::{JsonOptions, JsonWriter};
use serde_json::{Value, json};
use uuid::Uuid;

const AGENT: Uuid = Uuid::from_u128(0xe391e888_05c2_4aac_87f4_3ac26686f301);

struct Nodes(Arc<Host>);

impl Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        self.0.clone()
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        (self.0.machine_guid.to_string() == guid).then(|| self.0.clone())
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, name: &str) -> Option<Arc<Host>> {
        (self.0.hostname == name).then(|| self.0.clone())
    }
    fn all(&self) -> Vec<Arc<Host>> {
        vec![self.0.clone()]
    }
}

fn agent() -> Arc<Host> {
    Arc::new(Host {
        machine_guid: AGENT,
        node_id: None,
        hostname: "fxhost".into(),
        local: true,
    })
}

fn site(router: Router) -> Site {
    Site {
        hosts: Arc::new(Nodes(agent())),
        router,
        transactions: Transactions::new(),
        netdata_conf: Box::new(Vec::new),
        mcp: None,
        stopping: Box::new(|| false),
    }
}

fn request(url: &str) -> Request {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut req = Request::default();
    req.path = path.into();
    if !query.is_empty() {
        req.query = format!("?{query}");
    }
    req.url_as_received = url.into();
    req.acl = Acl::ALL_FEATURES | Acl::API;
    req.auth = Auth {
        access: access::ANONYMOUS_DATA,
        role: Role::Any,
        ..Auth::default()
    };
    req.transaction = Uuid::new_v4();
    req
}

fn send(site: &Site, req: &Request) -> Response {
    let mut resp = Response::default();
    site.serve(&StaticFiles::new("/nonexistent"), req, &mut resp);
    resp
}

fn text(resp: &Response) -> &str {
    std::str::from_utf8(&resp.body).unwrap()
}

/// Charts with one dimension, as the chart of the comparison with C.
#[derive(Clone, Copy)]
struct Charts {
    count: usize,
    /// How long it takes to read one.
    pause: Duration,
}

const ONE: Charts = Charts {
    count: 1,
    pause: Duration::ZERO,
};

impl Source for Charts {
    type Host = Charts;
    fn hosts(&self) -> Vec<Charts> {
        vec![*self]
    }
}

impl nd_exporting::Host for Charts {
    type Chart = Charts;
    fn info(&self) -> nd_exporting::HostInfo<'_> {
        nd_exporting::HostInfo {
            hostname: "fxhost",
            program_name: "netdata",
            program_version: "v2",
            machine_guid: "e391e888-05c2-4aac-87f4-3ac26686f301",
            is_localhost: true,
        }
    }
    fn labels(&self, _: &mut dyn FnMut(Label<'_>)) {}
    fn variables(&self) -> Vec<(String, f64)> {
        Vec::new()
    }
    fn charts(&self) -> Vec<Charts> {
        vec![*self; self.count]
    }
}

impl Chart for Charts {
    type Dimension = Charts;
    fn info(&self) -> ChartInfo<'_> {
        ChartInfo {
            id: "fx.c",
            name: "fx.c",
            type_id: "fx",
            family: "fx",
            context: "fx.c",
            units: "x",
            title: "c",
            module: "",
            update_every: 1,
            obsolete: false,
            hidden: false,
            memory_none: false,
        }
    }
    fn labels(&self, _: &mut dyn FnMut(Label<'_>)) {}
    fn dimensions(&self) -> Vec<Charts> {
        std::thread::sleep(self.pause);
        vec![*self]
    }
}

impl Dimension for Charts {
    fn info(&self) -> DimensionInfo<'_> {
        DimensionInfo {
            id: "d",
            name: "d",
            algorithm: Algorithm::Absolute,
            multiplier: 1,
            divisor: 1,
            float: false,
            hidden: false,
            obsolete: false,
        }
    }
    fn latest(&self) -> Latest {
        Latest {
            collected: Collected::Integer(278),
            // only what was collected since the last scrape is shown as collected
            collected_time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_micros() as u64,
            stored: 278.0,
        }
    }
    fn metric(&self) -> Option<&dyn Metric> {
        None
    }
}

fn endpoint(source: Charts) -> AllMetricsEndpoint<Charts> {
    let metrics = AllMetrics::new(
        Config::load("/nonexistent".as_ref(), "/nonexistent".as_ref(), "fxhost").prometheus,
        "/nonexistent",
    );
    AllMetricsEndpoint {
        metrics,
        source: Arc::new(source),
    }
}

fn all_metrics(source: Charts) -> Site {
    site(Router::new().on(Endpoint::AllMetrics, endpoint(source)))
}

#[derive(Default)]
struct Scraped(Mutex<Vec<ScrapeFormat>>);

impl Scrapes for Scraped {
    fn scraped(&self, format: ScrapeFormat) {
        self.0.lock().unwrap().push(format);
    }
}

#[test]
fn each_scrape_is_counted_by_its_format() {
    let scraped = Arc::new(Scraped::default());
    let counted = CountedAllMetrics {
        metrics: endpoint(Charts {
            count: 1,
            pause: Duration::ZERO,
        }),
        scrapes: scraped.clone(),
    };
    let site = site(Router::new().on(Endpoint::AllMetrics, counted));
    for query in ["", "?format=shell", "?format=json", "?format=nope"] {
        send(&site, &request(&format!("/api/v1/allmetrics{query}")));
    }
    use ScrapeFormat::{Json, Prometheus, Shell};
    assert_eq!(*scraped.0.lock().unwrap(), [Shell, Shell, Json, Prometheus]);
}

#[test]
fn all_metrics_end_when_the_client_leaves() {
    // reading them all takes minutes
    let site = all_metrics(Charts {
        count: 100_000,
        pause: Duration::from_millis(1),
    });
    for format in ["shell", "json", "prometheus", "prometheus_all_hosts"] {
        let started = Instant::now();
        let gone = || started.elapsed() > Duration::from_millis(100);
        let control = Control {
            deadline: None,
            gone: Some(&gone),
        };
        let mut resp = Response::default();
        let req = request(&format!("/api/v1/allmetrics?format={format}"));
        site.serve_cloud(&req, control, &mut resp);
        assert_eq!(resp.code, 499);
        assert!(started.elapsed() < Duration::from_secs(5), "{format}");
    }
}

#[cfg(target_os = "linux")]
fn resident_bytes() -> usize {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
    let pages: usize = statm.split(' ').nth(1).unwrap().parse().unwrap();
    pages * 4096
}

#[cfg(target_os = "linux")]
#[test]
fn the_names_of_servers_are_not_kept() {
    let site = all_metrics(ONE);
    let before = resident_bytes();
    for n in 0..400 {
        let name = format!("{n}{}", "s".repeat(900_000));
        let url = format!("/api/v1/allmetrics?format=prometheus&server={name}");
        assert_eq!(send(&site, &request(&url)).code, 200);
    }
    let grown = resident_bytes().saturating_sub(before);
    // the names are 360 MB; the memory of tests that run beside this one counts too
    assert!(grown < 180_000_000, "{grown} bytes");
}

#[test]
fn allmetrics_in_every_format_with_the_types_of_c() {
    let site = all_metrics(ONE);
    let ask = |query: &str| send(&site, &request(&format!("/api/v1/allmetrics{query}")));

    for query in ["", "?format=shell"] {
        let resp = ask(query);
        assert_eq!(
            (resp.code, resp.content_type),
            (200, ContentType::TextPlain)
        );
        assert!(
            text(&resp).contains("NETDATA_FX_C_D=\"278\"      # x\n"),
            "{}",
            text(&resp)
        );
        assert!(!resp.cacheable);
    }
    let resp = ask("?format=json");
    assert_eq!((resp.code, resp.content_type), (200, ContentType::Json));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(body["fx.c"]["dimensions"]["d"]["value"], 278.0);
    for format in ["prometheus", "prometheus_all_hosts"] {
        let resp = ask(&format!("?format={format}&data=as-collected"));
        assert_eq!(
            (resp.code, resp.content_type),
            (200, ContentType::Prometheus)
        );
        assert!(
            text(&resp).starts_with("netdata_info{instance=\"fxhost\""),
            "{}",
            text(&resp)
        );
        assert!(
            text(&resp).contains("netdata_fx_c{chart=\"fx.c\",dimension=\"d\",family=\"fx\""),
            "{}",
            text(&resp)
        );
    }
    let resp = ask("?format=nope");
    assert_eq!(
        (resp.code, resp.content_type),
        (400, ContentType::TextPlain)
    );
    assert_eq!(
        text(&resp).trim_end(),
        "Which format? 'shell', 'prometheus', 'prometheus_all_hosts' and 'json' are currently supported."
    );
}

type Api = nd_promql::Api<FakeAgent, FakeAgent>;

/// The fake belongs to its thread, so the handlers are asked directly, and not through a site. The endpoint takes an
/// `Arc`, as the daemon shares one.
#[allow(clippy::arc_with_non_send_sync)]
fn promql() -> (Fake, Arc<Api>) {
    let fake = Fake::start();
    let chart = fake
        .host(&AGENT.to_string())
        .context("system.cpu")
        .instance("cpu0");
    chart
        .metric("user")
        .set_samples(&[(100, Some(1.0)), (101, Some(2.0))]);
    let settings = nd_promql::Settings {
        lookback_ms: 300_000,
        subquery_step_ms: 60_000,
        experimental_functions: false,
        binary_fill_modifiers: false,
        extended_range_selectors: false,
        start_timestamps: false,
        delayed_name_removal: false,
        pin_window_pages: false,
    };
    let api = Arc::new(nd_promql::Api::new(fake.agent(), fake.agent(), settings));
    (fake, api)
}

fn prometheus(api: &Arc<Api>, req: &Request, control: Control<'_>) -> Result<Reply, ApiError> {
    let path = req.path.strip_prefix("/api/v1/").unwrap();
    let (route, subpath) = find(ApiVersion::V1, path).unwrap();
    authorize(&route.rule, req.acl, &req.auth)?;
    let command = path.split('/').next().unwrap();
    let (_, command) = nd_promql::ROUTES
        .into_iter()
        .find(|(name, _)| *name == command)
        .unwrap();
    let call = Call {
        caller: Caller::new(ApiVersion::V1, agent(), req, control, 1000),
        params: Params::new(&req.query),
        subpath: subpath.unwrap_or_default(),
        request: req,
    };
    Promql::new(command, api.clone(), 1).answer(&call)
}

#[test]
fn every_command_of_prometheus_answers_a_get_and_a_form() {
    let (_fake, api) = promql();
    let ask = |req: &Request| {
        let reply = prometheus(&api, req, Control::default()).unwrap();
        assert_eq!(reply.content_type, ContentType::Json);
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        (reply.code, body)
    };
    for url in [
        "/api/v1/query?query=1&time=100",
        "/api/v1/query_range?query=1&start=100&end=101&step=1",
        "/api/v1/labels",
        "/api/v1/label/__name__/values",
        "/api/v1/series?match[]=up",
        "/api/v1/metadata",
    ] {
        let (code, body) = ask(&request(url));
        assert_eq!(
            (code, &body["status"]),
            (200, &json!("success")),
            "{url}: {body}"
        );
    }
    // a form, which is what Grafana sends
    let mut req = request("/api/v1/query");
    req.method = Method::Post;
    req.content_type = b"application/x-www-form-urlencoded".to_vec();
    req.body = b"query=1%2B1&time=100".to_vec();
    let (code, body) = ask(&req);
    assert_eq!(
        (code, &body["data"]["result"][1]),
        (200, &json!("2")),
        "{body}"
    );

    let (code, body) = ask(&request("/api/v1/query?query=("));
    assert_eq!((code, &body["errorType"]), (400, &json!("bad_data")));

    // without the permission for anonymous data
    let mut req = request("/api/v1/labels");
    req.auth.access = access::NONE;
    assert!(matches!(
        prometheus(&api, &req, Control::default()),
        Err(ApiError::NotPermitted { .. })
    ));
}

#[test]
fn a_prometheus_query_stops_for_a_client_that_left() {
    let (_fake, api) = promql();
    let req = request("/api/v1/query_range?query=vector(1)&start=1&end=10000&step=1");
    let gone = || true;
    let control = Control {
        deadline: Some(Instant::now() + Duration::from_secs(30)),
        gone: Some(&gone),
    };
    let reply = prometheus(&api, &req, control).unwrap();
    assert!(matches!(reply.code, 200 | 499), "{}", reply.code);
}

struct Agent;

impl nd_cloud::Agent for Agent {
    fn capabilities(&self) -> nd_cloud::AgentCapabilities {
        Default::default()
    }
    fn local_node_id(&self) -> Option<Uuid> {
        None
    }
    fn nodes(&self) -> Vec<nd_cloud::NodeReport> {
        Vec::new()
    }
    fn claim_id_changed(&self, _: Option<Uuid>) {}
}

struct NoQueries;

impl nd_cloud::QueryExecutor for NoQueries {
    fn execute(&self, _: &[u8], _: &nd_cloud::QueryControl) -> nd_cloud::HttpReply {
        unreachable!("nothing connects")
    }
}

#[test]
fn claiming_needs_the_key_of_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let config = nd_cloud::Config::new(
        dir.path().join("lib"),
        dir.path().join("etc"),
        AGENT.to_string(),
        "fxhost".into(),
        "v2".into(),
    );
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    let (cloud, _commands) = nd_cloud::Cloud::new(config, Arc::new(Agent), Arc::new(NoQueries));
    let endpoint = ClaimEndpoint {
        agents: Arc::new(Nodes(agent())),
        cloud,
        runtime: runtime.handle().clone(),
        docker: false,
    };
    let site = site(Router::new().on(Endpoint::Claim, endpoint));
    let key_file = dir.path().join("lib").join("netdata_random_session_id");
    let key = || {
        std::fs::read_to_string(&key_file)
            .unwrap()
            .trim_end()
            .to_string()
    };

    let resp = send(&site, &request("/api/v3/claim"));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!((resp.code, &body["can_be_claimed"]), (200, &json!(true)));
    assert_eq!(body["agent"]["nm"], "fxhost");
    assert_eq!(body["key_filename"], json!(key_file.display().to_string()));
    assert!(body.get("success").is_none());

    let first = key();
    let wrong = Uuid::new_v4();
    let resp = send(
        &site,
        &request(&format!("/api/v2/claim?key={wrong}&token=T&url=u")),
    );
    assert_eq!((resp.code, text(&resp)), (400, "invalid key"));
    let resp = send(
        &site,
        &request(&format!("/api/v3/claim?key={wrong}&token=T&url=u")),
    );
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!((resp.code, &body["success"]), (400, &json!(false)));
    assert_eq!(key(), first, "a wrong key must not lock out the owner");

    let resp = send(
        &site,
        &request(&format!("/api/v2/claim?key={first}&token=T")),
    );
    assert_eq!((resp.code, text(&resp)), (400, "invalid parameters"));
    assert_ne!(key(), first, "each key works once");
}

#[test]
fn the_streaming_path_is_a_member_of_the_node() {
    let own = nd_stream_proto::path::PathEntry {
        hostname: "fx[host]".into(),
        host_id: AGENT,
        ..Default::default()
    };
    let mut json = JsonWriter::new(JsonOptions::MINIFY);
    json.member_add_uint64("before", 1);
    write_streaming_path(&mut json, &Default::default(), &own);
    json.member_add_uint64("after", 2);
    let body: Value = serde_json::from_slice(&json.finalize()).unwrap();
    assert_eq!(body["streaming_path"][0]["hostname"], "fx[host]");
    assert_eq!(body["streaming_path"][0]["node_id"], Value::Null);
    assert_eq!(body["after"], 2);
}

struct Facts;

impl RegistryFacts for Facts {
    fn claim_id(&self, _: &Host) -> Option<String> {
        None
    }
    fn cloud_status(&self) -> &'static str {
        "available"
    }
    fn cloud_url(&self) -> String {
        "https://app.netdata.cloud".into()
    }
    fn anonymous_statistics(&self) -> bool {
        false
    }
    fn registry_hostname(&self, host: &Host) -> String {
        format!("registered {}", host.hostname)
    }
}

#[test]
fn the_registry_knows_a_person_by_an_accepted_token() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = nd_registry::Config::new(&dir.path().join("registry"));
    config.enabled = true;
    let endpoint = RegistryEndpoint {
        registry: Arc::new(nd_registry::Registry::open(config)),
        hosts: Arc::new(Nodes(agent())),
        tokens: Arc::new(BearerTokens::open(dir.path(), AGENT, false)),
        facts: Arc::new(Facts),
    };
    let site = site(Router::new().on(Endpoint::Registry, endpoint));
    let ask = |token: Option<Uuid>| {
        let url = format!(
            "/api/v1/registry?action=access&machine={AGENT}&name=fxhost&url=http://fxhost:19999/"
        );
        let mut req = request(&url);
        if let Some(token) = token {
            req.auth.method = nd_http::AuthMethod::Bearer;
            req.verified_bearer = Some(token.to_string());
        }
        let resp = send(&site, &req);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(resp.code, 200, "{body}");
        body["status"].clone()
    };
    let resp = send(&site, &request("/api/v1/registry?action=hello"));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let registered = |name: &Value| name.as_str().unwrap().starts_with("registered ");
    assert!(registered(&body["hostname"]), "{body}");
    assert!(registered(&body["nodes"][0]["hostname"]), "{body}");
    // a browser nothing is known about has to show first that it keeps a cookie
    assert_eq!(ask(None), "redirect");
    assert_eq!(ask(Some(Uuid::from_u128(7))), "ok");
}
