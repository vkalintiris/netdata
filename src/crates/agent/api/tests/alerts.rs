// SPDX-License-Identifier: GPL-3.0-or-later
//! The API of alerts over a whole daemon.

#![allow(clippy::unwrap_used)]

mod alerts_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use alerts_support::scenario::lines;
use alerts_support::*;
use serde_json::Value;

const CHILD: &str = "cccccccc-0000-4000-8000-000000000001";
const AGENT: &str = "aaaaaaaa-0000-4000-8000-000000000001";

/// `{T}` and `{C}` in a request: the ids of a transition of `fx_value` on `fx.crit`, and of its configuration.
fn with_ids(url: &str, agent: &Agent) -> String {
    if !url.contains("{T}") && !url.contains("{C}") {
        return url.into();
    }
    let history = "/api/v3/alert_transitions?last=100&f_alert=fx_value&f_instance=fx.crit&after=-600&before=0";
    let body: Value = serde_json::from_str(&agent.get(history, None).1).unwrap();
    let first = &body["transitions"][0];
    url.replace("{T}", first["transition_id"].as_str().unwrap())
        .replace("{C}", first["config_hash_id"].as_str().unwrap())
}

/// What differs with every run, or holds paths and such of the machine: the recordings were made without it.
const DROPPED: &[&str] = &[
    "timings",
    "agents",
    "db",
    "versions",
    "now",
    "last_status_change",
    "last_updated",
    "next_update",
    "last_repeat",
    "delay_up_to_timestamp",
    "exec_run",
    "unique_id",
    "alarm_id",
    "alarm_event_id",
    "updates_id",
    "updated_by_id",
    "id",
    "latest_alarm_log_unique_id",
    "transition_id",
    "config_hash_id",
    "when",
    "tr_i",
    "tr_t",
    "tr_v",
    "t",
    "gi",
    "timestamp",
    "activeAt",
    "lastEvaluation",
    "evaluationTime",
    "duration",
    "non_clear_duration",
    "source",
    "raised_duration",
    "last_transition_value",
    "file",
    "src",
    "command",
    "exec",
    "version",
    "last_status_change_value",
    "last_scheduled_refresh",
];

/// A value without what differs, with times and ids as `~`.
fn comparable(value: &Value) -> Value {
    let dropped = |key: &str| DROPPED.contains(&key) || key.starts_with("netdata_host_label_");
    match value {
        Value::Object(members) => Value::Object(
            members
                .iter()
                .filter(|(key, _)| !dropped(key))
                .map(|(key, value)| match key.as_str() {
                    // the ids of the entry where the page ended
                    "nextCursor" => (key.clone(), "~".into()),
                    _ => (key.clone(), comparable(value)),
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(comparable).collect()),
        Value::Number(n) if n.as_f64().is_some_and(|n| n > 1_600_000_000.0) => "~".into(),
        Value::Number(n) => n.as_f64().into(),
        // ids, times in words, and where the rule is
        Value::String(text)
            if uuid::Uuid::try_parse(text).is_ok() && text != AGENT
                || text.starts_with("line=")
                || text
                    .get(..11)
                    .is_some_and(|date| date.ends_with('T') && date.starts_with("20")) =>
        {
            "~".into()
        }
        other => other.clone(),
    }
}

/// Where two values differ first.
fn difference(c: &Value, ours: &Value, at: &str) -> Option<String> {
    match (c, ours) {
        (Value::Object(c), Value::Object(ours)) => c
            .keys()
            .chain(ours.keys().filter(|key| !c.contains_key(*key)))
            .find_map(|key| match (c.get(key), ours.get(key)) {
                (Some(c), Some(ours)) => difference(c, ours, &format!("{at}.{key}")),
                (c, ours) => Some(format!("{at}.{key}: C {c:?}, ours {ours:?}")),
            }),
        (Value::Array(c), Value::Array(ours)) if c.len() == ours.len() => c
            .iter()
            .zip(ours)
            .enumerate()
            .find_map(|(i, (c, ours))| difference(c, ours, &format!("{at}[{i}]"))),
        (Value::Array(c), Value::Array(ours)) => {
            Some(format!("{at}: C has {}, we have {}", c.len(), ours.len()))
        }
        _ => (c != ours).then(|| format!("{at}: C {c}, ours {ours}")),
    }
}

/// The scenario of `scenario.rs` in a time that the test moves, and what a C daemon answered about it: stock alerts
/// off, the same files of `health.d` and `alerts.d`, asked 90 seconds after the start.
#[test]
fn answers_as_c_did() {
    let dir = tempfile::tempdir().unwrap();
    // with the drive, where the test was built on another system
    let config = std::path::absolute(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/alerts_support/config"
    ))
    .unwrap();
    let setup = Setup {
        config,
        state: dir.path().join("state"),
        stock: false,
        hostname: "fxagent".into(),
        guid: AGENT.into(),
    };
    let start = Real.us() / 1_000_000 - 100;
    let time = Arc::new(Played(AtomicU64::new(start * 1_000_000)));
    let agent = Agent::new(&setup, time.clone());
    let token = std::fs::read_to_string(setup.state.join("netdata.api.key")).unwrap();
    let token = Some(token.trim());

    let mut plugin = agent.plugin();
    let mut child = agent.child(CHILD, "fxchild");
    let mut rounds = nd_health::Rounds::default();
    let mut reply = Vec::new();
    for t in 0..=90u64 {
        time.0
            .store((start + t) * 1_000_000 + 1000, Ordering::Relaxed);
        for line in lines(t as i64, t == 0, None) {
            plugin.feed(line.as_bytes(), &mut reply).unwrap();
        }
        for line in lines(t as i64, t == 0, Some((start + t) as i64)) {
            child.feed(line.as_bytes(), &mut reply).unwrap();
        }
        agent.tick();
        agent.health.round(&mut rounds);
        agent.health.idle();
        // a daemon starts the rules of `alerts.d` after a minute
        if t >= 60 {
            agent.alerts.tick();
        }
        if t == 5 {
            for command in ["SILENCE&alarm=fx_silenced", "DISABLE&alarm=fx_disabled"] {
                let url = format!("/api/v1/manage/health?cmd={command}");
                assert_eq!(agent.get(&url, token).0, 200);
            }
        }
    }

    let recorded: Vec<Value> =
        serde_json::from_str(include_str!("alerts_support/recorded.json")).unwrap();
    let mut wrong = Vec::new();
    for case in &recorded {
        let url = with_ids(case["url"].as_str().unwrap(), &agent);
        let managed = url.contains("/manage/");
        let (code, body) = agent.get(&url, token.filter(|_| managed));
        let found = if i64::from(code) != case["code"].as_i64().unwrap() {
            Some(format!("status {code}: {body}"))
        } else if let Some(json) = case.get("json") {
            match serde_json::from_str::<Value>(&body) {
                Ok(ours) => difference(&comparable(json), &comparable(&ours), "$"),
                Err(error) => Some(format!("{error}: {body}")),
            }
        } else {
            (case["text"] != body.as_str()).then_some(body)
        };
        wrong.extend(found.map(|found| format!("{url}: {found}")));
    }
    // the tools of MCP about alerts, by the same rules
    let of_mcp: Vec<Value> =
        serde_json::from_str(include_str!("alerts_support/recorded_mcp.json")).unwrap();
    for case in &of_mcp {
        let tool = case["tool"].as_str().unwrap();
        let mut args = case["args"].clone();
        // the next page of the answer before
        if args["cursor"] == "{N}" {
            let mut first = args.clone();
            first.as_object_mut().unwrap().remove("cursor");
            let page: Value = serde_json::from_str(&agent.tool(tool, &first).1).unwrap();
            args["cursor"] = page["nextCursor"].clone();
        }
        let (code, body) = agent.tool(tool, &args);
        let found = if i64::from(code) != case["code"].as_i64().unwrap() {
            Some(format!("status {code}: {body}"))
        } else {
            match serde_json::from_str::<Value>(&body) {
                Ok(ours) => difference(&comparable(&case["json"]), &comparable(&ours), "$"),
                Err(error) => Some(format!("{error}: {body}")),
            }
        };
        wrong.extend(found.map(|found| format!("{tool} {args}: {found}")));
    }
    let bogus = serde_json::json!({"cursor": "bogus"});
    let (code, body) = agent.tool("list_alert_transitions", &bogus);
    assert_eq!((code, body.as_str()), (400, "Invalid cursor value"));
    agent.stop();
    assert!(
        wrong.is_empty(),
        "{} of {}: {wrong:#?}",
        wrong.len(),
        recorded.len() + of_mcp.len()
    );
}
