// SPDX-License-Identifier: GPL-3.0-or-later
//! The keys that open what is protected: bearer tokens that only Cloud gets, and the management key.

use std::fs;
use std::sync::Arc;

use nd_api::endpoints::{
    BearerGetToken, ChildTokens, FunctionCalls, ManagementKey, NodeFunctions, TokenRequest,
};
use nd_api::{BearerTokens, Caller, Cloud, Control, Reply, Transactions};
use nd_functions::{Access, Functions, HostFunctions, Limits};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, AuthMethod, Request, Role, access};
use nd_text::JsonWriter;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{AGENT, CHILD, CLAIM, Fixture, NODE, cloud_user};
use crate::support::{Nodes, anonymous, node};

#[test]
fn only_cloud_gets_tokens_and_only_for_this_agent() {
    let site = Fixture::new();
    let ids = |claim: Uuid, mg: Uuid, node: Uuid| {
        format!("?claim_id={claim}&machine_guid={mg}&node_id={node}")
    };
    let good = ids(CLAIM, AGENT, NODE);
    // a visitor is refused before anything is read
    let refused = site.get(&format!("/api/v3/bearer_get_token{good}")).0;
    assert!(matches!(refused, 403 | 412 | 451), "{refused}");

    let user = Auth {
        access: nd_http::access::ALL,
        ..cloud_user()
    };
    let ask = |url: &str| {
        let mut req = anonymous(url);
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
        let mut req = anonymous(path);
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

#[cfg(unix)]
#[test]
fn a_key_file_that_is_a_link_is_left_alone() {
    use std::{os::unix::fs::symlink, path::Path};

    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim");
    fs::write(&victim, "precious").unwrap();
    let key: &Path = &dir.path().join("key");
    symlink(&victim, key).unwrap();
    ManagementKey::open(key);
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert!(key.symlink_metadata().unwrap().is_symlink());
}

const ACCOUNT: Uuid = Uuid::from_u128(0x3333_3333_0000_4000_8000_0000_0000_0004);

struct Claimed;

impl Cloud for Claimed {
    fn claim_id(&self) -> Option<Uuid> {
        Some(CLAIM)
    }
    fn is_claim_id_of_any(&self, id: Uuid) -> bool {
        id == CLAIM
    }
    fn write_status(&self, _: &mut JsonWriter, _: i64) {}
}

/// The child, which is `local` when it speaks of itself.
fn child(local: bool) -> Arc<nd_api::Host> {
    let mut host = (*node(CHILD, "fxchild", local)).clone();
    host.node_id = Some(NODE);
    Arc::new(host)
}

struct Registered(Arc<HostFunctions>);

impl NodeFunctions for Registered {
    fn of(&self, machine_guid: &Uuid) -> Option<Arc<HostFunctions>> {
        (*machine_guid == CHILD).then(|| self.0.clone())
    }
}

#[test]
fn a_parent_gets_the_token_of_a_child_for_the_user_of_cloud() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let functions = Arc::new(Functions::new(Limits::default()));
    // what the child registers is what its parent sees of it
    let of_child = functions.host(());
    let calls = FunctionCalls {
        functions: functions.clone(),
        nodes: Arc::new(Registered(of_child.clone())),
        runtime: runtime.handle().clone(),
        transactions: Transactions::new(),
    };
    let tokens = Arc::new(BearerTokens::open(dir.path(), CHILD, true));
    let get_token = BearerGetToken {
        cloud: Arc::new(Claimed),
        tokens: tokens.clone(),
        children: Arc::new(calls.clone()),
    };
    assert!(get_token.register(&of_child, Arc::new(Nodes(vec![child(true)]))));
    // no client of the API can call it
    let everything = Access(access::ALL);
    let called = of_child.authorize(b"bearer_get_token", everything, false);
    assert!(called.is_err());

    let mut request = Request::default();
    request.auth = Auth {
        method: AuthMethod::Cloud,
        role: Role::Observer,
        access: access::ALL,
        user_name: "fx user".into(),
        account_id: ACCOUNT,
    };
    let asked = TokenRequest {
        claim_id: CLAIM.to_string(),
        machine_guid: CHILD.to_string(),
        node_id: NODE.to_string(),
    };
    let ask = |request: &Request, asked: &TokenRequest| -> (u16, Value) {
        let control = Control::default();
        let caller = Caller::new(ApiVersion::V2, child(false), request, control, 1000);
        let Reply { code, body, .. } = calls.get_token(&caller, asked).unwrap();
        (code, serde_json::from_slice(&body).unwrap())
    };

    let (code, answer) = ask(&request, &asked);
    assert_eq!(code, 200, "{answer}");
    assert_eq!(answer["mg"], CHILD.to_string());
    assert_eq!(answer["bearer_protection"], true);
    // the token is for the same user: asking again for him gives the one he has
    let issued = tokens.issue(&request.auth);
    assert_eq!(answer["token"], issued.token.to_string());
    assert_eq!(answer["expiration"], issued.expires);

    for (change, message) in [
        (
            TokenRequest {
                claim_id: ACCOUNT.to_string(),
                ..asked.clone()
            },
            "The request is for a different agent",
        ),
        (
            TokenRequest {
                node_id: ACCOUNT.to_string(),
                ..asked.clone()
            },
            "The request is missing or not matching local node UUIDs",
        ),
    ] {
        let (code, answer) = ask(&request, &change);
        assert_eq!(
            (code, &answer["errorMessage"]),
            (400, &Value::from(message))
        );
    }

    request.auth.method = AuthMethod::Bearer;
    let (code, answer) = ask(&request, &asked);
    let message = "Bearer tokens can only be provided via NC.";
    assert_eq!(
        (code, &answer["errorMessage"]),
        (400, &Value::from(message))
    );
}
