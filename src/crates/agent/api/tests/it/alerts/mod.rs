// SPDX-License-Identifier: GPL-3.0-or-later
//! The API of alerts over a whole daemon (`daemon.rs`), which `scenario.rs` feeds, against recordings of C.

mod daemon;
mod rules;
mod scenario;

use nd_model_test::{Cases, differences};
use serde_json::Value;

use daemon::{Daemon, Played};
use scenario::lines;

const CHILD: &str = "cccccccc-0000-4000-8000-000000000001";
pub const AGENT: &str = "aaaaaaaa-0000-4000-8000-000000000001";

/// `{T}` and `{C}` in a request: the ids of a transition of `fx_value` on `fx.crit`, and of its configuration.
fn with_ids(url: &str, agent: &Daemon) -> String {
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

/// Where our answer is not that of C.
fn wrong(c: &Value, ours: &str) -> Vec<String> {
    match serde_json::from_str::<Value>(ours) {
        Ok(ours) => differences(&comparable(c), &comparable(&ours), |_, _, _| false),
        Err(error) => vec![format!("{error}: {ours}")],
    }
}

/// The scenario of `scenario.rs` in a time that the test moves, and what a C daemon answered about it: stock alerts
/// off, the same files of `health.d` and `alerts.d`, asked 90 seconds after the start.
#[test]
fn answers_as_c_did() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let start = nd_base::now_s() as u64 - 100;
    let time = Played::at(start * 1_000_000);
    let agent = Daemon::new(&state, time.clone());
    let token = std::fs::read_to_string(state.join("netdata.api.key")).unwrap();
    let token = Some(token.trim());

    let mut plugin = agent.plugin();
    let mut child = agent.child(CHILD, "fxchild");
    let mut rounds = nd_health::Rounds::default();
    let mut reply = Vec::new();
    for t in 0..=90u64 {
        time.set((start + t) * 1_000_000 + 1000);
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
        serde_json::from_str(include_str!("../../fixtures/alerts/recorded.json")).unwrap();
    let mut cases = Cases::default();
    for case in &recorded {
        let url = with_ids(case["url"].as_str().unwrap(), &agent);
        let managed = url.contains("/manage/");
        let (code, body) = agent.get(&url, token.filter(|_| managed));
        let found = if i64::from(code) != case["code"].as_i64().unwrap() {
            vec![format!("status {code}: {body}")]
        } else if let Some(json) = case.get("json") {
            wrong(json, &body)
        } else if case["text"] != body.as_str() {
            vec![body]
        } else {
            Vec::new()
        };
        cases.add(&url, found);
    }
    // the tools of MCP about alerts, by the same rules
    let of_mcp: Vec<Value> =
        serde_json::from_str(include_str!("../../fixtures/alerts/recorded_mcp.json")).unwrap();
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
            vec![format!("status {code}: {body}")]
        } else {
            wrong(&case["json"], &body)
        };
        cases.add(&format!("{tool} {args}"), found);
    }
    let bogus = serde_json::json!({"cursor": "bogus"});
    let (code, body) = agent.tool("list_alert_transitions", &bogus);
    assert_eq!((code, body.as_str()), (400, "Invalid cursor value"));
    agent.stop();
    cases.end();
}
