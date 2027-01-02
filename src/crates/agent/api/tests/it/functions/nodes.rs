// SPDX-License-Identifier: GPL-3.0-or-later
//! `functions` of v2 and v3: one node of the model with functions, one without. The members and their order are
//! those that the C daemon gave.

use std::sync::Arc;

use nd_api::endpoints::*;
use nd_api::*;
use nd_base::{DbMode, Seconds};
use nd_functions::{Access, Definition, Functions, Limits, Origin, local};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, Request};
use nd_model::HostSpec;
use nd_model_test::{World, host_spec, memory};
use nd_system_info::{BuildInfo, BuildInputs, Directories, SystemInfo};
use serde_json::{Value, json};
use uuid::Uuid;

use super::Registered;
use crate::support::{self, AGENT, Nodes, Quiet, agent};

const CHILD: Uuid = Uuid::from_u128(0xc2);
const NOW: Seconds = 1_800_000_000;

fn add_host(hosts: &Arc<nd_model::Hosts>, name: &str, guid: Uuid) {
    let mut system = SystemInfo::default();
    system.mc_version = 1;
    let guid_text = guid.to_string();
    let spec = HostSpec {
        system: Arc::new(system),
        mode: DbMode::DbEngine,
        history: 600,
        tiers: memory(600),
        ..host_spec(&guid_text, name)
    };
    if guid == AGENT {
        hosts.define_localhost(&spec, NOW).unwrap();
    } else {
        hosts.define_host(&spec, NOW).unwrap();
    }
}

struct Fixture {
    site: Site,
    _runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let registry = Arc::new(Functions::new(Limits::default()));
    let functions = registry.host(());
    let definition = Definition {
        name: b"fx-admin",
        help: b"Admins only",
        tags: b"top",
        timeout_s: 10,
        priority: 90,
        version: 2,
        access: Access(access::SIGNED_ID),
    };
    let provider = local(|_| nd_functions::Reply::json(200, "{}"));
    assert!(functions.register(Origin::Daemon, definition, provider));

    let World { hosts, contexts } = World::new(NOW);
    add_host(&hosts, "fxhost", AGENT);
    add_host(&hosts, "other", CHILD);

    let stubs = Arc::new(Quiet { started: NOW - 450 });
    let view = Arc::new(AgentView {
        hosts,
        contexts,
        build: Arc::new(BuildInfo::new(BuildInputs {
            version: "v2".into(),
            configure: String::new(),
            sqlite_version: String::new(),
            directories: Directories::default(),
        })),
        cloud: stubs.clone(),
        bearer: Arc::new(BearerTokens::open(dir.path(), AGENT, false)),
        alerts: stubs.clone(),
        streams: stubs.clone(),
        ml: stubs.clone(),
        agent: stubs,
    });
    let endpoint = FunctionsEndpoint::new(view, Arc::new(Registered(functions)));
    let router = Router::new().on(Endpoint::Functions, endpoint);
    let site = support::site(Nodes(vec![agent()]), router);
    Fixture {
        site,
        _runtime: runtime,
        _dir: dir,
    }
}

fn ask(site: &Fixture, version: ApiVersion, query: &str) -> (String, Value) {
    let version = if version == ApiVersion::V3 { 3 } else { 2 };
    let mut req = Request::default();
    req.path = format!("/api/v{version}/functions");
    req.query = query.into();
    req.acl = Acl::ALL_FEATURES | Acl::API;
    req.auth = Auth {
        access: access::ANONYMOUS_DATA,
        ..Auth::default()
    };
    let resp = support::send(&site.site, &req);
    let body = String::from_utf8(resp.body).unwrap();
    assert_eq!(resp.code, 200, "{body}");
    let value = serde_json::from_str(&body).unwrap();
    (body, value)
}

#[test]
fn the_functions_of_every_node_with_who_has_each() {
    let site = fixture();
    let (text, body) = ask(&site, ApiVersion::V3, "");
    let order: Vec<usize> = [
        "\"api\"",
        "\"nodes\"",
        "\"functions\"",
        "\"versions\"",
        "\"agents\"",
        "\"timings\"",
    ]
    .iter()
    .map(|member| text.find(member).unwrap())
    .collect();
    assert!(order.is_sorted(), "{text}");
    assert_eq!(body["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(
        body["nodes"][0]["st"],
        json!({"ai": 0, "code": 200, "msg": ""})
    );
    assert_eq!(
        body["functions"],
        json!([{
            "name": "fx-admin", "help": "Admins only", "ni": [0], "priority": 90, "version": 2,
            "tags": "top", "access": ["signed-in"]
        }])
    );
    assert_eq!(body["versions"]["nodes_hard_hash"], 1);
}

#[test]
fn a_model_gets_a_shorter_form_and_nodes_can_be_chosen() {
    let site = fixture();
    let (_, body) = ask(&site, ApiVersion::V2, "?options=minify,mcp");
    assert!(body.get("api").is_none() && body.get("timings").is_none());
    assert!(body["functions"][0].get("ni").is_none());
    assert_eq!(body["nodes"][0]["hostname"], "fxhost");

    let (_, body) = ask(
        &site,
        ApiVersion::V3,
        "?options=debug&nodes=nomatch&scope_nodes=fx*",
    );
    assert_eq!(
        body["request"]["mode"],
        json!(["versions", "agents", "nodes"])
    );
    assert_eq!(body["request"]["scope"], json!({"scope_nodes": "fx*"}));
    assert_eq!(body["request"]["selectors"], json!({"nodes": "nomatch"}));
    assert_eq!(
        (&body["nodes"], &body["functions"]),
        (&json!([]), &json!([]))
    );
}
