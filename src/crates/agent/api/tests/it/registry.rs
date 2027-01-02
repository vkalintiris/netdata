// SPDX-License-Identifier: GPL-3.0-or-later
//! The registry: who a browser is, by the token that it brings.

use std::sync::Arc;

use nd_api::endpoints::*;
use nd_api::*;
use serde_json::Value;
use uuid::Uuid;

use crate::support::{AGENT, Nodes, agent, anonymous, send, site};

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
        hosts: Arc::new(Nodes(vec![agent()])),
        tokens: Arc::new(BearerTokens::open(dir.path(), AGENT, false)),
        facts: Arc::new(Facts),
    };
    let router = Router::new().on(Endpoint::Registry, endpoint);
    let site = site(Nodes(vec![agent()]), router);
    let ask = |token: Option<Uuid>| {
        let url = format!(
            "/api/v1/registry?action=access&machine={AGENT}&name=fxhost&url=http://fxhost:19999/"
        );
        let mut req = anonymous(&url);
        if let Some(token) = token {
            req.auth.method = nd_http::AuthMethod::Bearer;
            req.verified_bearer = Some(token.to_string());
        }
        let resp = send(&site, &req);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(resp.code, 200, "{body}");
        body["status"].clone()
    };
    let resp = send(&site, &anonymous("/api/v1/registry?action=hello"));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    let registered = |name: &Value| name.as_str().unwrap().starts_with("registered ");
    assert!(registered(&body["hostname"]), "{body}");
    assert!(registered(&body["nodes"][0]["hostname"]), "{body}");
    // a browser nothing is known about has to show first that it keeps a cookie
    assert_eq!(ask(None), "redirect");
    assert_eq!(ask(Some(Uuid::from_u128(7))), "ok");
}
