// SPDX-License-Identifier: GPL-3.0-or-later
//! A parent asks a child for a token: from one side of the function `bearer_get_token` to the other.

use std::sync::Arc;

use nd_api::endpoints::{BearerGetToken, ChildTokens, FunctionCalls, NodeFunctions, TokenRequest};
use nd_api::{BearerTokens, Caller, Cloud, Control, Host, Hosts, Reply, Transactions};
use nd_functions::{Access, Functions, HostFunctions, Limits};
use nd_http::route::ApiVersion;
use nd_http::{Auth, AuthMethod, Request, Role, access};
use nd_text::JsonWriter;
use serde_json::Value;
use uuid::Uuid;

const CHILD: Uuid = Uuid::from_u128(0xcccc_cccc_0000_4000_8000_0000_0000_0001);
const NODE: Uuid = Uuid::from_u128(0x1111_1111_0000_4000_8000_0000_0000_0002);
const CLAIM: Uuid = Uuid::from_u128(0x2222_2222_0000_4000_8000_0000_0000_0003);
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

fn child(local: bool) -> Arc<Host> {
    Arc::new(Host {
        machine_guid: CHILD,
        node_id: Some(NODE),
        hostname: "fxchild".into(),
        local,
    })
}

/// The child as it knows itself.
struct Itself;

impl Hosts for Itself {
    fn localhost(&self) -> Arc<Host> {
        child(true)
    }
    fn by_guid(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn all(&self) -> Vec<Arc<Host>> {
        vec![child(true)]
    }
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
    let get_token = Arc::new(BearerGetToken {
        cloud: Arc::new(Claimed),
        tokens: tokens.clone(),
        children: Arc::new(calls.clone()),
    });
    assert!(get_token.register(&of_child, Arc::new(Itself)));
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
