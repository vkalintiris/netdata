//! `function`, `functions` and `config` behind a whole site, with the real registries of functions and configurations.
//!
//! The statuses and bodies of refusals, and the headers, are those that the C daemon gave to the same requests with
//! a plugin that had the same functions.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use nd_api::endpoints::*;
use nd_api::*;
use nd_dyncfg::{Cmds, ConfigType, Declaration, DynCfg, SourceType, Status};
use nd_functions::{
    Access, Definition, Functions, HostFunctions, Invocation, Limits, Origin, Provider, Responder,
    local,
};
use nd_http::{
    Acl, Auth, AuthMethod, CloudScope, ContentType, Method, Request, Response, Role, StaticFiles,
};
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

struct Registered(Arc<HostFunctions>);

impl NodeFunctions for Registered {
    fn of(&self, machine_guid: &Uuid) -> Option<Arc<HostFunctions>> {
        (*machine_guid == AGENT).then(|| self.0.clone())
    }
}

/// A plugin that never answers, and remembers that it was told to give up.
#[derive(Default)]
struct Silent {
    cancelled: OnceLock<Uuid>,
    timeout_s: OnceLock<i32>,
    pending: std::sync::Mutex<Vec<Responder>>,
}

impl Provider for Silent {
    fn start(&self, call: Invocation, responder: Responder) {
        let _ = self.timeout_s.set(call.timeout_s);
        responder.progress(3, 4);
        self.pending.lock().unwrap().push(responder);
    }
    fn cancel(&self, transaction: Uuid) {
        let _ = self.cancelled.set(transaction);
    }
}

/// The configurations of the fixture plugin of the comparison with C.
struct Owner;

impl nd_dyncfg::Configurable for Owner {
    fn handle(&self, request: &nd_dyncfg::Request<'_>) -> nd_functions::Reply {
        use nd_dyncfg::Action;
        let json = |status, body: &str| nd_functions::Reply::json(status, body.to_string());
        match request.action {
            Action::Get => json(200, r#"{"url":"http://127.0.0.1/","update_every":5}"#),
            Action::Schema => json(200, r#"{"jsonSchema":{"type":"object"}}"#),
            _ => nd_dyncfg::message(202, "accepted"),
        }
    }
}

struct Fixture {
    site: Arc<Site>,
    silent: Arc<Silent>,
    transactions: Arc<Transactions>,
    functions: Arc<Functions>,
    _dyncfg: Arc<DynCfg>,
    _runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

fn register(on: &HostFunctions, name: &str, access: u32, provider: Arc<dyn Provider>) {
    let definition = Definition {
        name: name.as_bytes(),
        help: b"A test function",
        tags: b"top",
        timeout_s: 10,
        priority: 0,
        version: 1,
        access: Access(access),
    };
    assert!(on.register(Origin::Daemon, definition, provider));
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let functions = Arc::new(Functions::new(Limits::default()));
        let host = functions.host(());
        let transactions = Transactions::new();
        let echo = local(|call| {
            let payload = call.payload.as_deref().map(String::from_utf8_lossy);
            let body = json!({"command": call.command, "payload": payload, "source": call.source});
            nd_functions::Reply::json(200, body.to_string())
        });
        register(&host, "fx-table", 0, echo.clone());
        register(&host, "fx-admin", nd_http::access::ALL, echo.clone());
        register(&host, "__fx-hidden", 0, echo);
        let page = local(|_| {
            let format = nd_functions::ResultFormat::Html;
            nd_functions::Reply::new(200, format, "<p>page</p>")
        });
        register(&host, "fx-page", 0, page);
        let silent = Arc::new(Silent::default());
        register(&host, "fx-slow", 0, silent.clone());
        assert!(register_api_calls(
            &host,
            "fxhost".into(),
            transactions.clone()
        ));

        let settings = nd_dyncfg::Settings {
            varlib_dir: dir.path().into(),
            user_config_dir: dir.path().into(),
            stock_config_dir: dir.path().into(),
            host: AGENT,
        };
        let agent = || nd_dyncfg::Agent {
            machine_guid: AGENT.to_string(),
            node_id: None,
            name: "fxhost".into(),
        };
        let dyncfg = DynCfg::new(settings, host.clone(), runtime.handle().clone(), agent);
        let declare = |id, config_type, cmds: &[Cmds]| {
            let declaration = Declaration {
                id,
                path: "/collectors/fx",
                status: Status::Accepted,
                config_type,
                source_type: SourceType::Internal,
                source: "fixture",
                cmds: Cmds(cmds.iter().fold(0, |all, cmd| all | cmd.0)),
                view_access: Access(0),
                edit_access: Access(0),
            };
            assert!(dyncfg.add(&declaration, Arc::new(Owner)));
        };
        declare(
            "fx:single",
            ConfigType::Single,
            &[Cmds::SCHEMA, Cmds::GET, Cmds::UPDATE],
        );
        declare(
            "fx:tmpl",
            ConfigType::Template,
            &[Cmds::SCHEMA, Cmds::ADD, Cmds::TEST],
        );

        let agent = Arc::new(Host {
            machine_guid: AGENT,
            node_id: None,
            hostname: "fxhost".into(),
            local: true,
        });
        let nodes = Arc::new(Registered(host));
        let calls = FunctionCalls {
            functions: functions.clone(),
            nodes: nodes.clone(),
            runtime: runtime.handle().clone(),
            transactions: transactions.clone(),
        };
        let router = Router::new()
            .on(Endpoint::Function, FunctionEndpoint(calls.clone()))
            .on(Endpoint::FunctionsV1, FunctionsV1(nodes))
            .on(Endpoint::Config, ConfigEndpoint(calls));
        let site = Arc::new(Site {
            hosts: Arc::new(Nodes(agent)),
            router,
            transactions: transactions.clone(),
            netdata_conf: Box::new(Vec::new),
            mcp: None,
            stopping: Box::new(|| false),
        });
        Self {
            site,
            silent,
            transactions,
            functions,
            _dyncfg: dyncfg,
            _runtime: runtime,
            _dir: dir,
        }
    }

    fn send(&self, req: &Request) -> Response {
        let mut resp = Response::default();
        self.site
            .serve(&StaticFiles::new("/nonexistent"), req, &mut resp);
        resp
    }

    fn ask(&self, req: &Request) -> (u16, Value) {
        let resp = self.send(req);
        assert_eq!(resp.content_type, ContentType::Json, "{:?}", resp.body);
        (resp.code, serde_json::from_slice(&resp.body).unwrap())
    }

    fn get(&self, url: &str) -> (u16, Value) {
        self.ask(&anonymous(url))
    }

    fn admin(&self, url: &str, body: &str) -> (u16, Value) {
        let mut req = admin(url);
        if !body.is_empty() {
            req.method = Method::Post;
            req.body = body.into();
        }
        self.ask(&req)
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
    req.transaction = Uuid::new_v4();
    req
}

fn anonymous(url: &str) -> Request {
    let mut req = request(url);
    req.auth = Auth {
        access: access::ANONYMOUS_DATA,
        role: Role::Any,
        ..Auth::default()
    };
    req
}

fn admin(url: &str) -> Request {
    let mut req = request(url);
    req.client.ip = "127.0.0.1".into();
    req.auth = Auth {
        method: AuthMethod::Bearer,
        role: Role::Admin,
        access: nd_http::access::ALL,
        user_name: "tester".into(),
        account_id: Uuid::from_u128(9),
    };
    req
}

const SIGN_IN: &str = "You need to be authenticated via Netdata Cloud Single-Sign-On (SSO) to access this \
    feature. Sign-in on this dashboard, or access your Netdata via https://app.netdata.cloud.";

fn refusal(status: u16, message: &str) -> (u16, Value) {
    (status, json!({"status": status, "errorMessage": message}))
}

#[test]
fn a_function_gets_the_command_the_payload_and_who_asks() {
    let site = Fixture::new();
    // the requests of the skills: a POST with the parameters in the body, and arguments in the name
    let (code, body) = site.admin("/api/v3/function?function=fx-table", r#"{"info":true}"#);
    assert_eq!(code, 200);
    assert_eq!(body["command"], "fx-table");
    assert_eq!(body["payload"], r#"{"info":true}"#);
    assert_eq!(
        body["source"],
        "method=api-bearer,role=admin,permissions=0x7ff,user=tester,\
         account=00000000000000000000000000000009,ip=127.0.0.1"
    );
    let (code, body) =
        site.get("/api/v1/function?function=fx-table info after:-600&timeout=120000&last=200");
    assert_eq!(code, 200);
    assert_eq!(body["command"], "fx-table info after:-600");
    assert_eq!(body["payload"], Value::Null);
    assert_eq!(body["source"], "method=none,role=any,permissions=0x8");
    // a node can be named in the path
    let url = format!("/host/{AGENT}/api/v3/function?function=fx-table");
    assert_eq!(site.get(&url).0, 200);
}

#[test]
fn refusals_of_functions_are_those_of_c() {
    let site = Fixture::new();
    let none = "No function given to execute.";
    assert_eq!(site.get("/api/v3/function"), refusal(400, none));
    assert_eq!(site.get("/api/v3/function?function="), refusal(400, none));
    assert_eq!(
        site.get("/api/v1/function?function=nope"),
        refusal(
            404,
            "This feature is not available on this host at this time."
        )
    );
    assert_eq!(
        site.get("/api/v3/function?function=fx-admin"),
        refusal(412, SIGN_IN)
    );
    let hidden = "This feature is not available via this API.";
    assert_eq!(
        site.get("/api/v3/function?function=__fx-hidden"),
        refusal(412, hidden)
    );
    assert_eq!(
        site.admin("/api/v3/function?function=__fx-hidden", ""),
        refusal(403, hidden)
    );
    // the second would end the message to a plugin early; the text of the parser is another than in C
    for payload in ["not json", "{\"a\":1}\nFUNCTION_PAYLOAD_END"] {
        let (code, body) = site.admin("/api/v3/function?function=fx-table", payload);
        assert_eq!(code, 400, "{payload}");
        assert!(
            body["errorMessage"]
                .as_str()
                .unwrap()
                .starts_with("invalid JSON: ")
        );
    }
    let resp = site.send(&anonymous("/api/v3/function?function=nope"));
    assert!(!resp.cacheable);
}

#[test]
fn a_call_ends_with_its_timeout_or_when_the_client_goes() {
    let site = Fixture::new();
    let url = "/api/v3/function?function=fx-slow&timeout=1";
    let started = Instant::now();
    assert_eq!(
        site.get(url),
        refusal(
            504,
            "Timeout while waiting for a response from the plugin that serves this features"
        )
    );
    assert!(started.elapsed() >= Duration::from_secs(1));

    let req = anonymous("/api/v3/function?function=fx-slow");
    let id = req.transaction;
    let started = Instant::now();
    let gone = move || Instant::now() > started + Duration::from_millis(100);
    let control = Control {
        deadline: None,
        gone: Some(&gone),
    };
    let mut resp = Response::default();
    site.site.serve_cloud(&req, control, &mut resp);
    assert_eq!(resp.code, 499);
    assert_eq!(site.functions.running(), 0);
    // the progress of the plugin is that of the request
    let seen = site.transactions.get(id).unwrap();
    assert_eq!((seen.done, seen.all), (3, 4));
    assert!(site.silent.cancelled.get().is_some());

    // a deadline of Cloud is not a client that left
    let control = Control {
        deadline: Some(Instant::now() + Duration::from_millis(30)),
        gone: None,
    };
    let mut resp = Response::default();
    let req = anonymous("/api/v3/function?function=fx-slow");
    site.site.serve_cloud(&req, control, &mut resp);
    assert_eq!(resp.code, 504);
}

#[test]
fn a_page_of_a_plugin_is_kept_apart() {
    let site = Fixture::new();
    let resp = site.send(&anonymous("/api/v3/function?function=fx-page"));
    assert_eq!((resp.code, resp.content_type), (200, ContentType::Html));
    assert!(resp.headers.contains("Content-Security-Policy: sandbox"));
}

#[test]
fn functions_v1_lists_what_users_may_see() {
    let site = Fixture::new();
    let (code, body) = site.get("/api/v1/functions");
    assert_eq!(code, 200);
    let names: Vec<&String> = body["functions"].as_object().unwrap().keys().collect();
    assert_eq!(
        names,
        [
            "fx-admin",
            "fx-page",
            "fx-slow",
            "fx-table",
            "netdata-api-calls"
        ]
    );
    let calls = &body["functions"]["netdata-api-calls"];
    assert_eq!(calls["priority"], 101);
    assert_eq!(
        calls["access"],
        json!(["signed-in", "same-space", "sensitive-data"])
    );
    assert_eq!(calls["options"], json!(["GLOBAL"]));
}

#[test]
fn the_api_calls_are_a_table() {
    let site = Fixture::new();
    site.get("/api/v3/function?function=nope");
    let (code, body) = site.admin("/api/v3/function?function=netdata-api-calls", "");
    assert_eq!(code, 200);
    for (member, value) in [
        ("hostname", json!("fxhost")),
        ("status", json!(200)),
        ("type", json!("table")),
        ("update_every", json!(1)),
        ("has_history", json!(false)),
        ("default_sort_column", json!("Started")),
    ] {
        assert_eq!(body[member], value, "{member}");
    }
    let rows = body["data"].as_array().unwrap();
    let of = |url: &str| rows.iter().find(|row| row[3] == url).unwrap();
    let done = of("/api/v3/function?function=nope");
    assert_eq!(done[5], "finished");
    assert_eq!(done[6], "100.00 %");
    assert_eq!(done[8], 404);
    assert_eq!(done[11], json!({"severity": "warning"}));
    let running = of("/api/v3/function?function=netdata-api-calls");
    assert_eq!(
        (&running[5], &running[8]),
        (&json!("in-progress"), &Value::Null)
    );
    // the columns, as C writes them
    let columns = body["columns"].as_object().unwrap();
    assert_eq!(columns.len(), 12);
    assert_eq!(columns["Transaction"]["unique_key"], true);
    assert_eq!(columns["Duration"]["units"], "ms");
    assert_eq!(columns["Size"]["visible"], false);
    assert_eq!(columns["rowOptions"]["visualization"], "rowOptions");
    assert_eq!(columns["rowOptions"]["dummy"], true);
}

#[test]
fn the_requests_of_the_dashboard_and_the_skills_for_configurations() {
    let site = Fixture::new();
    for url in [
        "/api/v3/config?action=tree&path=/",
        "/api/v1/config",
        &format!("/host/{AGENT}/api/v1/config?action=tree&path=/collectors/fx"),
    ] {
        let (code, body) = site.get(url);
        assert_eq!(code, 200, "{url}");
        assert_eq!(body["version"], 1);
        assert_eq!(body["agent"]["nm"], "fxhost");
        assert_eq!(
            body["tree"]["/collectors/fx"]["fx:single"]["type"],
            "single"
        );
    }
    let (code, body) = site.get("/api/v1/config?action=tree&path=/nothing");
    assert_eq!((code, &body["tree"]), (200, &json!({})));

    let (code, body) = site.admin("/api/v3/config?action=schema&id=fx:tmpl", "");
    assert_eq!(
        (code, body),
        (200, json!({"jsonSchema": {"type": "object"}}))
    );
    let (code, body) = site.admin("/api/v3/config?action=get&id=fx:single", "");
    assert_eq!((code, &body["update_every"]), (200, &json!(5)));
    let url = "/api/v3/config?action=add&id=fx:tmpl&name=new1";
    assert_eq!(site.admin(url, r#"{"url":"x"}"#).0, 202);
    let url = "/api/v3/config?action=update&id=fx:single&timeout=1";
    assert_eq!(site.admin(url, r#"{"url":"y"}"#).0, 202);
}

#[test]
fn refusals_of_configurations_are_those_of_c() {
    let site = Fixture::new();
    for (query, message) in [
        ("action=get", "Invalid id"),
        ("action=zz&id=fx:single", "Invalid action"),
        ("action=add&id=fx:tmpl", "Invalid name"),
        ("action=add&id=fx:tmpl&name=a b", "Invalid name"),
    ] {
        let url = format!("/api/v3/config?{query}");
        assert_eq!(site.get(&url), refusal(400, message), "{query}");
    }
    for query in ["action=get&id=fx:single", "action=enable&id=fx:single"] {
        let url = format!("/api/v3/config?{query}");
        assert_eq!(site.get(&url), refusal(412, SIGN_IN), "{query}");
    }
    assert_eq!(
        site.admin("/api/v3/config?action=get&id=fx:nothere", ""),
        refusal(404, "Unknown config id given.")
    );
    let (code, body) = site.admin("/api/v3/config?action=update&id=fx:single", "{bad");
    assert_eq!(code, 400);
    assert!(
        body["errorMessage"]
            .as_str()
            .unwrap()
            .starts_with("invalid JSON: ")
    );
    for (query, message) in [
        (
            "action=update&id=fx:single",
            "this action requires a payload",
        ),
        (
            "action=remove&id=fx:single",
            "this command is not supported by this configuration node",
        ),
    ] {
        let url = format!("/api/v3/config?{query}");
        let message = format!("dyncfg functions intercept: {message}");
        let expected = (400, json!({"status": 400, "message": message}));
        assert_eq!(site.admin(&url, ""), expected, "{query}");
    }
}

/// Answers every endpoint, so that only the access lists can refuse.
struct Allowed;

impl Handler for Allowed {
    fn handle(&self, _: &Call<'_>) -> Result<Reply, ApiError> {
        Ok(Reply::json("{}"))
    }
}

/// What the connection to Cloud does with a request: a signed in user, on a port with the features of the scope.
struct Cloud(Arc<Site>);

impl nd_http::Handler for Cloud {
    fn handle(&self, req: &Request, resp: &mut Response) {
        let mut req = req.clone();
        req.auth = admin("/").auth;
        self.0.serve_cloud(&req, Control::default(), resp);
    }
}

#[test]
fn cloud_with_a_license_manager_gets_nodes_and_nothing_else() {
    let router = Endpoint::ALL
        .into_iter()
        .fold(Router::new(), |router, endpoint| {
            router.on(endpoint, Allowed)
        });
    let site = Arc::new(Site {
        hosts: Arc::new(Nodes(Arc::default())),
        router,
        transactions: Transactions::new(),
        netdata_conf: Box::new(Vec::new),
        mcp: None,
        stopping: Box::new(|| false),
    });
    let code = |path: &str, scope| {
        let raw = format!("GET {path} HTTP/1.1\r\n\r\n");
        let cloud = Cloud(site.clone());
        nd_http::execute_cloud(raw.as_bytes(), &cloud, &Default::default(), None, scope).code
    };
    for path in [
        "/api/v3/data",
        "/api/v1/data?chart=system.cpu",
        "/api/v3/weights",
        "/api/v3/contexts",
        "/api/v1/allmetrics",
        "/api/v1/query?query=1",
        "/api/v3/function?function=fx-table",
        "/api/v3/functions",
        "/api/v3/config?action=tree",
        "/api/v3/alerts",
        "/api/v1/alarms",
        "/api/v3/alert_transitions",
    ] {
        assert_eq!(code(path, CloudScope::Full), 200, "{path}");
        assert_eq!(code(path, CloudScope::LicenseManager), 451, "{path}");
    }
    for path in ["/api/v3/nodes", "/api/v3/node_instances", "/api/v3/me"] {
        assert_eq!(code(path, CloudScope::LicenseManager), 200, "{path}");
    }
}

struct Web(Arc<Site>);

impl nd_http::Handler for Web {
    fn lane(&self, req: &Request) -> nd_http::Lane {
        self.0.lane(req)
    }

    fn handle(&self, req: &Request, resp: &mut Response) {
        self.0.serve(&StaticFiles::new("/nonexistent"), req, resp);
    }
}

/// Behind the web server a function that hangs takes neither a thread nor, once the client leaves, anything else.
#[test]
fn functions_that_hang_hold_no_thread() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let site = Fixture::new();
    let config = nd_http::Config {
        bind_to: "127.0.0.1:0=dashboard".into(),
        ..nd_http::Config::default()
    };
    let guard = site._runtime.enter();
    let server = nd_http::Server::bind(config, Arc::new(Web(site.site.clone()))).unwrap();
    let address = server.listeners()[0].address.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = site._runtime.spawn(server.run(async {
        let _ = stopped.await;
    }));
    drop(guard);

    let ask = |function: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        let limit = Some(Duration::from_secs(10));
        stream.set_read_timeout(limit).unwrap();
        // the plugin would have a lifetime
        let query = format!("function={function}&timeout=4000000000");
        write!(stream, "GET /api/v3/function?{query} HTTP/1.1\r\n\r\n").unwrap();
        stream
    };
    let running = |n: usize| {
        let started = Instant::now();
        while site.functions.running() != n {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let hanging: Vec<_> = (0..50).map(|_| ask("fx-slow")).collect();
    running(50);
    let mut reply = String::new();
    ask("fx-table").read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert!(reply.contains("fx-table"));

    let slow = |t: &Transaction| t.query.contains("fx-slow");
    assert!(
        site.transactions
            .list()
            .iter()
            .filter(|t| slow(t))
            .all(|t| t.finished.is_none())
    );
    drop(hanging);
    running(0);
    let ended = site.transactions.list();
    let codes = ended
        .iter()
        .filter(|t| slow(t))
        .map(|t| t.finished.unwrap().code);
    assert!(codes.eq([499; 50]));
    stop.send(()).unwrap();
    site._runtime.block_on(served).unwrap();
}

/// Who runs a function asks for more time than any plugin may have.
#[test]
fn a_timeout_has_an_upper_limit() {
    let site = Fixture::new();
    let seen = site.silent.clone();
    let req = anonymous("/api/v3/function?function=fx-slow&timeout=4000000000");
    let started = Instant::now();
    let gone = || started.elapsed() > Duration::from_millis(50);
    let control = Control {
        deadline: None,
        gone: Some(&gone),
    };
    site.site
        .serve_cloud(&req, control, &mut Response::default());
    assert_eq!(seen.timeout_s.get(), Some(&3600));
}
