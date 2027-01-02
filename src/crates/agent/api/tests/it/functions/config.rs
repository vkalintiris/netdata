// SPDX-License-Identifier: GPL-3.0-or-later
//! `config`: the tree of configurations and the commands on them.

use serde_json::json;

use super::{Fixture, SIGN_IN, refusal};
use crate::support::AGENT;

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
