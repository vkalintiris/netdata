// SPDX-License-Identifier: GPL-3.0-or-later
//! `claim`: who may connect the agent to Cloud.

use std::sync::Arc;

use nd_api::endpoints::*;
use nd_api::*;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::support::{AGENT, Nodes, agent, anonymous, send, site, text};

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
        agents: Arc::new(Nodes(vec![agent()])),
        cloud,
        runtime: runtime.handle().clone(),
        docker: false,
    };
    let router = Router::new().on(Endpoint::Claim, endpoint);
    let site = site(Nodes(vec![agent()]), router);
    let key_file = dir.path().join("lib").join("netdata_random_session_id");
    let key = || {
        std::fs::read_to_string(&key_file)
            .unwrap()
            .trim_end()
            .to_string()
    };

    let resp = send(&site, &anonymous("/api/v3/claim"));
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!((resp.code, &body["can_be_claimed"]), (200, &json!(true)));
    assert_eq!(body["agent"]["nm"], "fxhost");
    assert_eq!(body["key_filename"], json!(key_file.display().to_string()));
    assert!(body.get("success").is_none());

    let first = key();
    let wrong = Uuid::new_v4();
    let resp = send(
        &site,
        &anonymous(&format!("/api/v2/claim?key={wrong}&token=T&url=u")),
    );
    assert_eq!((resp.code, text(&resp)), (400, "invalid key"));
    let resp = send(
        &site,
        &anonymous(&format!("/api/v3/claim?key={wrong}&token=T&url=u")),
    );
    let body: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!((resp.code, &body["success"]), (400, &json!(false)));
    assert_eq!(key(), first, "a wrong key must not lock out the owner");

    let resp = send(
        &site,
        &anonymous(&format!("/api/v2/claim?key={first}&token=T")),
    );
    assert_eq!((resp.code, text(&resp)), (400, "invalid parameters"));
    assert_ne!(key(), first, "each key works once");
}
