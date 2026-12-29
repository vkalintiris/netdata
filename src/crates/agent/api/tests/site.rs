//! The endpoints behind a whole site, asked as the web server, Cloud and MCP ask.
//!
//! The answers were compared with those of the C daemon by `examples/compare.rs` against `examples/serve.rs`.

use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_api::endpoints::*;
use nd_api::*;
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, AuthMethod, Method, Request, Response, Role, StaticFiles, Transport};
use nd_text::JsonWriter;
use serde_json::{Value, json};
use uuid::Uuid;

const AGENT: Uuid = Uuid::from_u128(0x4471bbcc_8981_4a77_837e_c48a5f2abaa4);
const NODE: Uuid = Uuid::from_u128(0xa1);
const CLAIM: Uuid = Uuid::from_u128(0xc1);
const CHILD: Uuid = Uuid::from_u128(0xc2);

struct World {
    hosts: Vec<Arc<Host>>,
    claimable: AtomicBool,
    accepting: AtomicBool,
    claims: Mutex<Vec<(String, String, String)>>,
}

impl World {
    fn new() -> Arc<Self> {
        let host = |machine_guid, node_id, hostname: &str, local| {
            Arc::new(Host {
                machine_guid,
                node_id: Some(node_id),
                hostname: hostname.into(),
                local,
            })
        };
        Arc::new(Self {
            hosts: vec![
                host(AGENT, NODE, "agent", true),
                host(CHILD, Uuid::from_u128(0xa2), "child", false),
            ],
            claimable: AtomicBool::new(true),
            accepting: AtomicBool::new(true),
            claims: Mutex::default(),
        })
    }

    fn find(&self, is: impl Fn(&Host) -> bool) -> Option<Arc<Host>> {
        self.hosts.iter().find(|h| is(h)).cloned()
    }
}

impl Hosts for World {
    fn localhost(&self) -> Arc<Host> {
        self.hosts[0].clone()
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
        self.hosts.clone()
    }
}

impl Cloud for World {
    fn claim_id(&self) -> Option<Uuid> {
        Some(CLAIM)
    }
    fn is_claim_id_of_any(&self, id: Uuid) -> bool {
        id == CLAIM
    }
    fn can_be_claimed(&self) -> bool {
        self.claimable.load(Ordering::Relaxed)
    }
    fn claim(&self, claim: &Claim<'_>) -> Result<(), String> {
        if claim.token == "refused" {
            return Err("Cloud said no".into());
        }
        let claim = (claim.url.into(), claim.token.into(), claim.rooms.into());
        self.claims.lock().unwrap().push(claim);
        Ok(())
    }
    fn write_status(&self, json: &mut JsonWriter, _: i64) {
        json.member_add_object("cloud");
        json.object_close();
    }
}

impl ChildTokens for World {
    fn get_token(&self, caller: &Caller<'_>, _: &TokenRequest) -> Result<Reply, ApiError> {
        Ok(Reply::json(format!("\"asked {}\"", caller.host.hostname)))
    }
}

impl StreamState for World {
    fn receivers(&self) -> usize {
        3
    }
    fn accepts_children(&self) -> bool {
        self.accepting.load(Ordering::Relaxed)
    }
    fn status(&self, host: &Host) -> Option<ChildStatus> {
        Some(ChildStatus {
            db_status: "online",
            db_liveness: "stale",
            ingest_type: if host.local { "localhost" } else { "archived" },
            ingest_status: if host.local { "online" } else { "archived" },
            first: 10,
            last: 20,
        })
    }
}

impl HealthCommands for World {
    fn manage(&self, params: &Params) -> Reply {
        Reply::new(
            nd_http::ContentType::TextPlain,
            params.get("cmd").unwrap_or_default(),
        )
    }
}

/// Answers when the control tells it to stop.
struct Slow;

impl Handler for Slow {
    fn handle(&self, call: &Call<'_>) -> Result<Reply, ApiError> {
        loop {
            call.caller.control.check()?;
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    world: Arc<World>,
    tokens: Arc<BearerTokens>,
    site: Site,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let world = World::new();
        let agent = world.localhost();
        let tokens = Arc::new(BearerTokens::open(dir.path(), AGENT, false));
        let transactions = Transactions::new();
        let key = ManagementKey::open(&dir.path().join("netdata.api.key"));
        let router = Router::new()
            .on(Endpoint::Me, Me)
            .on(Endpoint::Settings, Settings::new(dir.path()))
            .on(
                Endpoint::Claim,
                ClaimEndpoint::new(dir.path(), agent.clone(), world.clone(), false),
            )
            .on(
                Endpoint::StreamInfo,
                StreamInfo {
                    hosts: world.clone(),
                    streams: world.clone(),
                },
            )
            .on(
                Endpoint::Manage,
                Manage {
                    key,
                    health: world.clone(),
                },
            )
            .on(
                Endpoint::BearerProtection,
                BearerProtection {
                    agent,
                    cloud: world.clone(),
                    tokens: tokens.clone(),
                },
            )
            .on(
                Endpoint::BearerGetToken,
                BearerGetToken {
                    cloud: world.clone(),
                    tokens: tokens.clone(),
                    children: world.clone(),
                },
            )
            .on(
                Endpoint::Progress,
                ProgressEndpoint {
                    transactions: transactions.clone(),
                    ask_function: Box::new(|_| {}),
                },
            )
            .on(Endpoint::Weights, Slow);
        let site = Site {
            hosts: world.clone(),
            router,
            transactions,
            netdata_conf: Box::new(Vec::new),
            mcp: None,
            stopping: Box::new(|| false),
        };
        Self {
            dir,
            world,
            tokens,
            site,
        }
    }

    fn send(&self, req: &Request) -> (u16, String) {
        let mut resp = Response::default();
        self.site
            .serve(&StaticFiles::new("/nonexistent"), req, &mut resp);
        (resp.code, String::from_utf8(resp.body).unwrap())
    }

    fn get(&self, url: &str) -> (u16, String) {
        self.send(&request(url))
    }

    fn json(&self, url: &str) -> (u16, Value) {
        let (code, body) = self.get(url);
        (code, serde_json::from_str(&body).unwrap())
    }

    fn put(&self, url: &str, body: &str) -> (u16, String) {
        let mut req = request(url);
        req.method = Method::Put;
        req.body = body.into();
        self.send(&req)
    }

    fn key(&self) -> String {
        let text = fs::read_to_string(self.dir.path().join("netdata_random_session_id")).unwrap();
        text.trim_end().to_string()
    }
}

/// An anonymous visitor on a port with every feature.
fn request(url: &str) -> Request {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let mut req = Request::default();
    req.path = path.into();
    if !query.is_empty() {
        req.query = format!("?{query}");
    }
    req.acl = Acl::ALL_FEATURES | Acl::API;
    req.auth = Auth {
        access: access::ANONYMOUS_DATA,
        role: Role::Any,
        ..Auth::default()
    };
    req.transaction = Uuid::new_v4();
    req
}

fn cloud_user() -> Auth {
    Auth {
        method: AuthMethod::Cloud,
        role: Role::Admin,
        access: access::from_name("signed-in")
            | access::from_name("same-space")
            | access::from_name("sensitive-data"),
        user_name: "a user".into(),
        account_id: Uuid::from_u128(5),
    }
}

#[test]
fn access_is_checked_before_the_handler() {
    let site = Fixture::new();
    let mut req = request("/api/v1/manage/health");
    req.acl = Acl::DASHBOARD;
    assert_eq!(site.send(&req).0, 451);
    // the lists do not matter to the open ones
    req.path = "/api/v3/me".into();
    req.acl = Acl::NONE;
    assert_eq!(site.send(&req).0, 200);

    let mut req = request("/api/v3/weights");
    req.auth.access = access::NONE;
    // who is not signed in is told to, who is may not
    assert_eq!(site.send(&req).0, 412);
    req.auth.access = access::SIGNED_ID;
    assert_eq!(site.send(&req).0, 403);
}

#[test]
fn unserved_and_unknown_paths_are_not_found() {
    let site = Fixture::new();
    assert!(site.site.router.missing().any(|e| e == Endpoint::Info));
    let (code, body) = site.get("/api/v3/info");
    assert_eq!(
        (code, body.as_str()),
        (404, "Unsupported API command: info")
    );
    let (code, body) = site.get("/api/v3/<script>");
    assert_eq!(
        (code, body.as_str()),
        (404, "Unsupported API command: &lt;script&gt;")
    );
    assert_eq!(site.get("/api/v3/me/../../etc/passwd").0, 400);
    assert_eq!(site.get("/host/..%2f..%2fetc/api/v3/me").0, 404);
}

#[test]
fn cloud_brings_its_own_deadline_and_cancellation() {
    let site = Fixture::new();
    let mut req = request("/host/child/api/v3/weights");
    req.client.transport = Transport::Cloud;
    let ask = |control: Control<'_>| {
        let mut resp = Response::default();
        site.site.serve_cloud(&req, control, &mut resp);
        resp.code
    };
    let deadline = Some(Instant::now() + Duration::from_millis(5));
    assert_eq!(
        ask(Control {
            deadline,
            gone: None
        }),
        504
    );
    let calls = Mutex::new(0);
    let gone = || {
        *calls.lock().unwrap() += 1;
        *calls.lock().unwrap() > 3
    };
    assert_eq!(
        ask(Control {
            deadline: None,
            gone: Some(&gone)
        }),
        499
    );
}

/// What MCP does: a typed request, without a URL.
#[test]
fn a_typed_request_needs_no_http() {
    let site = Fixture::new();
    let auth = cloud_user();
    let http = Request::default();
    let mut caller = Caller::new(
        ApiVersion::V3,
        site.world.localhost(),
        &http,
        Control::default(),
        1,
    );
    caller.auth = &auth;
    let rule = &of(ApiVersion::V3, Endpoint::StreamInfo).unwrap().rule;
    authorize(rule, caller.acl, caller.auth).unwrap();
    let endpoint = StreamInfo {
        hosts: site.world.clone(),
        streams: site.world.clone(),
    };
    let reply = endpoint.run(&caller, &Some(CHILD.to_string())).unwrap();
    let json: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(json["ingest_status"], "archived");
}

#[test]
fn a_busy_parent_makes_children_wait() {
    let site = Fixture::new();
    let url = format!("/api/v3/stream_info?machine_guid={CHILD}");
    assert_eq!(site.json(&url).1["ingest_status"], "archived");
    site.world.accepting.store(false, Ordering::Relaxed);
    let (code, json) = site.json(&url);
    assert_eq!(
        (code, &json["ingest_status"], &json["nodes"]),
        (200, &json!("initializing"), &json!(2))
    );
    assert_eq!(site.json("/api/v3/stream_info").0, 404);
}

#[test]
fn claiming_needs_the_key_and_each_key_works_once() {
    let site = Fixture::new();
    let key = site.key();
    let mode = fs::metadata(site.dir.path().join("netdata_random_session_id"))
        .unwrap()
        .mode();
    assert_eq!(mode & 0o777 & !0o640, 0);

    let (code, json) = site.json("/api/v3/claim");
    assert_eq!((code, &json["can_be_claimed"]), (200, &json!(true)));
    assert_eq!(json["agent"]["nm"], "agent");
    assert!(json.get("success").is_none());

    let rest = "&token=T&url=https://app.netdata.cloud&rooms=a,b";
    let wrong = Uuid::new_v4();
    assert_eq!(
        site.get(&format!("/api/v2/claim?key={wrong}{rest}")),
        (400, "invalid key".into())
    );
    assert_eq!(
        site.json(&format!("/api/v3/claim?key={wrong}{rest}")).1["success"],
        false
    );
    assert_eq!(site.key(), key, "a wrong key must not lock out the owner");

    let bad = format!("/api/v2/claim?key={key}&token=T&url=http://a/%0a[global]");
    assert_eq!(
        site.get(&bad.replace("%0a", "\n")),
        (400, "invalid parameters".into())
    );
    let second = site.key();
    assert_ne!(second, key);
    assert_eq!(site.get(&format!("/api/v2/claim?key={key}{rest}")).0, 400);
    assert!(site.world.claims.lock().unwrap().is_empty());

    let (code, json) = site.json(&format!("/api/v3/claim?key={second}&token=refused&url=u"));
    assert_eq!(
        (code, &json["success"], &json["message"]),
        (200, &json!(false), &json!("Cloud said no"))
    );
    let (code, json) = site.json(&format!("/api/v3/claim?key={}{rest}", site.key()));
    assert_eq!((code, &json["success"]), (200, &json!(true)));
    assert!(json.get("key_filename").is_none());
    let claim = ("https://app.netdata.cloud".into(), "T".into(), "a,b".into());
    assert_eq!(*site.world.claims.lock().unwrap(), [claim]);

    // a claimed agent ignores even the right key
    site.world.claimable.store(false, Ordering::Relaxed);
    let (code, json) = site.json(&format!("/api/v3/claim?key={}{rest}", site.key()));
    assert_eq!(
        (code, json.get("success"), &json["can_be_claimed"]),
        (200, None, &json!(false))
    );
    assert_eq!(site.world.claims.lock().unwrap().len(), 1);
}

#[test]
fn settings_keep_the_version_and_stay_in_their_file() {
    let site = Fixture::new();
    let url = "/api/v3/settings";
    assert_eq!(site.json(url), (200, json!({"version": 1})));
    assert_eq!(site.put(url, r#"{"version":1,"a":[1]}"#).0, 200);
    assert_eq!(site.put(url, r#"{"version":1,"a":[2]}"#).0, 409);
    assert_eq!(site.json(url).1, json!({"version": 2, "a": [1]}));
    assert_eq!(site.get("/api/v3/settings?file=../x").0, 400);
    assert_eq!(site.get("/host/child/api/v3/settings").0, 400);

    // a link where the new file is made does not lead out of the directory
    let victim = site.dir.path().join("victim");
    fs::write(&victim, "precious").unwrap();
    symlink(&victim, site.dir.path().join("settings/default.new")).unwrap();
    assert_eq!(site.put(url, r#"{"version":2}"#).0, 200);
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert_eq!(site.json(url).1, json!({"version": 3}));

    let directory = fs::metadata(site.dir.path().join("settings")).unwrap();
    assert_eq!(directory.mode() & 0o022, 0);
    // a C daemon would take a deeper file as damaged
    let nested = |n| format!(r#"{{"version":3,"x":{}{}}}"#, "[".repeat(n), "]".repeat(n));
    assert_eq!(site.put(url, &nested(40)).0, 400);
    assert_eq!(site.put(url, &nested(30)).0, 200);

    fs::write(site.dir.path().join("settings/default"), "broken").unwrap();
    assert_eq!(site.json(url).1, json!({"version": 1}));
}

#[test]
fn only_cloud_gets_tokens_and_only_for_this_agent() {
    let site = Fixture::new();
    let ids = |claim: Uuid, mg: Uuid, node: Uuid| {
        format!("?claim_id={claim}&machine_guid={mg}&node_id={node}")
    };
    let good = ids(CLAIM, AGENT, NODE);
    // a visitor is refused before anything is read
    let anonymous = site.get(&format!("/api/v3/bearer_get_token{good}")).0;
    assert!(matches!(anonymous, 403 | 412 | 451), "{anonymous}");

    let user = Auth {
        access: nd_http::access::ALL,
        ..cloud_user()
    };
    let ask = |url: &str| {
        let mut req = request(url);
        req.acl = Acl::ALL_FEATURES | Acl::ACLK;
        req.auth = user.clone();
        site.send(&req)
    };
    for bad in [
        ids(CHILD, AGENT, NODE),
        ids(CLAIM, CHILD, NODE),
        ids(CLAIM, AGENT, CLAIM),
        "?".into(),
    ] {
        assert_eq!(ask(&format!("/api/v3/bearer_get_token{bad}")).0, 400);
        assert_eq!(
            ask(&format!(
                "/api/v3/bearer_protection{bad}&bearer_protection=on"
            ))
            .0,
            400
        );
    }
    assert!(!site.tokens.is_protected());
    assert_eq!(
        ask(&format!(
            "/api/v3/bearer_protection{good}&bearer_protection=maybe"
        ))
        .0,
        400
    );
    let (code, body) = ask(&format!(
        "/api/v3/bearer_protection{good}&bearer_protection=ON"
    ));
    assert_eq!((code, site.tokens.is_protected()), (200, true), "{body}");

    let (code, body) = ask(&format!("/api/v3/bearer_get_token{good}"));
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (code, &json["mg"], &json["bearer_protection"]),
        (200, &json!(AGENT.to_string()), &json!(true))
    );
    let nd_http::Bearer::Identity(auth) = site.tokens.lookup(json["token"].as_str().unwrap())
    else {
        panic!("the token is not known");
    };
    assert_eq!(
        auth,
        Auth {
            method: AuthMethod::Bearer,
            ..user.clone()
        }
    );

    let child = ids(CLAIM, CHILD, Uuid::from_u128(0xa2));
    assert_eq!(
        ask(&format!("/host/child/api/v3/bearer_get_token{child}")).1,
        "\"asked child\""
    );
}

#[test]
fn management_needs_the_key_of_the_file() {
    let site = Fixture::new();
    let key = fs::read_to_string(site.dir.path().join("netdata.api.key")).unwrap();
    let ask = |path: &str, token: Option<&str>| {
        let mut req = request(path);
        req.auth_token = token.map(Into::into);
        site.send(&req)
    };
    let url = "/api/v1/manage/health?cmd=LIST";
    assert_eq!(ask(url, Some(&key)), (200, "LIST".into()));
    for wrong in [
        None,
        Some(""),
        Some(&key[1..]),
        Some(&Uuid::nil().to_string()),
    ] {
        assert_eq!(ask(url, wrong), (403, "Auth Error\n".into()));
    }
    assert_eq!(ask("/api/v1/manage/health/x", Some(&key)).0, 404);
    // the same key after a restart
    let again = ManagementKey::open(&site.dir.path().join("netdata.api.key"));
    drop(again);
    assert_eq!(
        fs::read_to_string(site.dir.path().join("netdata.api.key")).unwrap(),
        key
    );
}

#[test]
fn progress_of_a_running_and_a_finished_request() {
    let site = Fixture::new();
    let mut slow = request("/api/v3/weights");
    slow.transaction = Uuid::from_u128(77);
    let url = format!("/api/v3/progress?transaction={}", slow.transaction.simple());
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let gone = || stop.load(Ordering::Relaxed);
            let mut resp = Response::default();
            site.site.serve_cloud(
                &slow,
                Control {
                    deadline: None,
                    gone: Some(&gone),
                },
                &mut resp,
            );
        });
        while site.site.transactions.get(slow.transaction).is_none() {
            std::thread::yield_now();
        }
        assert_eq!(site.json(&url).1["working"], 0);
        site.site.transactions.expect(slow.transaction, 8);
        site.site.transactions.step(slow.transaction, 2);
        assert_eq!(site.json(&url).1["progress"], 25);
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap();
    });
    let json = site.json(&url).1;
    assert_eq!(
        (&json["progress"], &json["now_ut"]),
        (&json!(100), &Value::Null)
    );
    let finished = site
        .site
        .transactions
        .get(slow.transaction)
        .unwrap()
        .finished
        .unwrap();
    assert_eq!(finished.code, 499);
    assert_eq!(site.json("/api/v3/progress").0, 400);
}

#[test]
fn a_key_file_that_is_a_link_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim");
    fs::write(&victim, "precious").unwrap();
    let key: &Path = &dir.path().join("key");
    symlink(&victim, key).unwrap();
    ManagementKey::open(key);
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert!(key.symlink_metadata().unwrap().is_symlink());
}
