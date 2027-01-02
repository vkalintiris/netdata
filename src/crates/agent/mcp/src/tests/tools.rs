// SPDX-License-Identifier: GPL-3.0-or-later
//! What the tools take from a call and from who makes it.

use serde_json::{Value, json};

use super::world::World;
use crate::Hooks;

#[test]
fn every_tool_that_is_listed_is_known() {
    let names: Vec<String> = crate::tools::list()
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names.len(), 13);
    let world = World::new();
    for name in names {
        let message =
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name}});
        let answer = world
            .server
            .message(
                &world.admin(),
                message.to_string().as_bytes(),
                &Hooks::default(),
            )
            .unwrap();
        assert!(!answer.contains("Unknown tool"), "{answer}");
    }
}

#[test]
fn a_caller_without_rights_is_refused_by_the_tools() {
    let world = World::new();
    let nobody = world.client(Default::default());
    for name in [
        "list_metrics",
        "list_nodes",
        "list_functions",
        "query_metrics",
        "find_anomalous_metrics",
        "list_raised_alerts",
        "execute_function",
    ] {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": name, "arguments": {"nodes": ["child-a"], "node": "agent", "function": "fx-table"}}});
        let answer = world
            .server
            .message(&nobody, message.to_string().as_bytes(), &Hooks::default())
            .unwrap();
        assert!(answer.contains("not allowed"), "{name}: {answer}");
    }
    assert!(world.alerts.list.lock().unwrap().is_empty());
    assert!(world.asked.lock().unwrap().is_empty());
}

#[test]
fn what_is_asked_of_alerts_is_what_c_asks() {
    let world = World::new();
    let call = |name: &str, arguments: Value| {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}});
        world
            .server
            .message(
                &world.anonymous(),
                message.to_string().as_bytes(),
                &Hooks::default(),
            )
            .unwrap()
    };
    let answer = call(
        "list_raised_alerts",
        json!({"nodes": ["child-a", "child-b"], "metrics": ["disk.io"], "alerts": "disk*", "after": -5}),
    );
    assert!(answer.contains(r#"{\"alerts\":[]}"#), "{answer}");
    call("list_running_alerts", json!({"cardinality_limit": 7}));
    assert_eq!(
        *world.alerts.list.lock().unwrap(),
        [
            crate::AlertsQuestion {
                raised: true,
                nodes: Some("child-a|child-b".into()),
                contexts: Some("disk.io".into()),
                alerts: Some("disk*".into()),
                after: 0,
                before: 0,
                limit: 200,
            },
            crate::AlertsQuestion {
                after: -3600,
                limit: 7,
                ..Default::default()
            },
        ]
    );

    call(
        "list_alert_transitions",
        json!({"status": ["CRITICAL", "WARNING"], "roles": ["sysadmin"], "metrics": ["disk.io"],
            "cursor": "1700000000.1700000000000000.33333333-0000-4000-8000-000000000003", "timeout": 5}),
    );
    assert_eq!(
        *world.alerts.transitions.lock().unwrap(),
        [crate::TransitionsQuestion {
            status: Some("CRITICAL|WARNING".into()),
            roles: Some("sysadmin".into()),
            contexts: Some("disk.io".into()),
            after: -3600,
            before: 0,
            timeout_ms: 5000,
            last: 100,
            cursor: Some("1700000000.1700000000000000.33333333-0000-4000-8000-000000000003".into()),
            ..Default::default()
        }]
    );
}

#[test]
fn a_baseline_is_read_and_one_that_is_not_given_comes_before_the_window() {
    let world = World::new();
    let now = world.now.load(std::sync::atomic::Ordering::Relaxed);
    let find = |arguments: Value| {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "find_correlated_metrics", "arguments": arguments}});
        let answer = world
            .server
            .message(
                &world.anonymous(),
                message.to_string().as_bytes(),
                &Hooks::default(),
            )
            .unwrap();
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let text = answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let window = json!({"after": now - 90, "before": now - 30, "nodes": ["child-b"]});
    let found = find(window.clone());
    assert!(!found["results"].as_array().unwrap().is_empty(), "{found}");

    // the window itself as its own baseline: nothing changed in volume
    let mut same = window;
    same["baseline_after"] = (now - 90).into();
    same["baseline_before"] = (now - 30).into();
    assert_ne!(find(same)["results"], found["results"]);
}
