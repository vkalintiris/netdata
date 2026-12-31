// SPDX-License-Identifier: GPL-3.0-or-later
//! `execute_function` against C: the recorded answers and what the plugin was asked, and the cases of C's unit test
//! (`mcp-tools-execute-function-unittest.c`).

use serde_json::{Value, json};

use super::world::{Asked, World};
use super::{as_result, cases, differences, differs_on_purpose, mend_examples, request};
use crate::{Client, Hooks};

/// The words of a line of the plugins protocol, quoted or not.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        let (word, after) = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
            None => rest.split_once(' ').unwrap_or((rest, "")),
        };
        words.push(word.to_string());
        rest = after.trim_start();
    }
    words
}

/// What C's plugin logged, as [`Asked`].
fn calls_of_c(log: &str) -> Vec<Asked> {
    let mut calls = Vec::new();
    let mut lines = log.lines();
    while let Some(line) = lines.next() {
        let words = words(line);
        let payload = if words.first().is_some_and(|w| w == "FUNCTION_PAYLOAD") {
            let body: String = lines
                .by_ref()
                .take_while(|l| !l.starts_with("FUNCTION_PAYLOAD_END"))
                .collect();
            serde_json::from_str(&body).unwrap()
        } else {
            Value::Null
        };
        if words.first().is_some_and(|w| w.starts_with("FUNCTION")) && words.len() > 5 {
            calls.push(Asked {
                timeout_s: words[2].parse().unwrap(),
                command: words[3].clone(),
                source: words[5].clone(),
                payload,
            });
        }
    }
    calls
}

#[test]
fn answers_and_calls_are_those_of_c() {
    let world = World::new();
    let client = world.anonymous();
    let mut failed = Vec::new();
    for case in cases(include_str!("fixtures/exec.json")) {
        let label = case["label"].as_str().unwrap();
        world.asked.lock().unwrap().clear();
        let ours = world
            .server
            .message(&client, request(&case).as_bytes(), &Hooks::default())
            .unwrap();
        let ours: Value = serde_json::from_str(&ours).unwrap();
        let mut c: Value = serde_json::from_str(case["reply"].as_str().unwrap()).unwrap();
        as_result(&mut c, &request(&case));
        mend_examples(&mut c);
        let mut out = Vec::new();
        differences("", &ours, &c, &mut out);
        let asked = world.asked.lock().unwrap().clone();
        let asked_of_c = calls_of_c(case["calls"].as_str().unwrap());
        if asked != asked_of_c {
            out.insert(0, format!("calls {asked:?}\n    | {asked_of_c:?}"));
        }
        if differs_on_purpose(label) {
            continue;
        }
        if !out.is_empty() {
            out.truncate(4);
            failed.push(format!("{label}\n    {}", out.join("\n    ")));
        }
    }
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

fn run(world: &World, client: &Client, arguments: Value) -> Value {
    let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "execute_function", "arguments": arguments}});
    let answer = world
        .server
        .message(client, message.to_string().as_bytes(), &Hooks::default())
        .unwrap();
    serde_json::from_str(&answer).unwrap()
}

#[test]
fn a_protected_function_is_refused_before_anything_of_it_is_asked() {
    let world = World::new();
    let answer = run(
        &world,
        &world.anonymous(),
        json!({"node": "agent", "function": "fx-secret"}),
    );
    assert_eq!(
        answer["result"]["content"][0]["text"],
        "You are not authorized to execute function 'fx-secret' on node 'agent'."
    );
    assert!(world.asked.lock().unwrap().is_empty());

    let answer = run(
        &world,
        &world.admin(),
        json!({"node": "agent", "function": "fx-secret"}),
    );
    assert!(answer["result"]["isError"].is_null(), "{answer}");
}

#[test]
fn a_function_is_asked_about_once_with_the_rights_of_who_calls() {
    let world = World::new();
    for _ in 0..2 {
        run(
            &world,
            &world.anonymous(),
            json!({"node": "agent", "function": "fx-table"}),
        );
    }
    let asked = world.asked.lock().unwrap().clone();
    let commands: Vec<&str> = asked.iter().map(|a| a.command.as_str()).collect();
    assert_eq!(commands, ["fx-table info", "fx-table", "fx-table"]);
    assert!(asked.iter().all(|a| a.source.contains("permissions=0x8,")));

    // what one caller was told is not shown to another with other rights
    run(
        &world,
        &world.admin(),
        json!({"node": "agent", "function": "fx-table"}),
    );
    assert_eq!(world.asked.lock().unwrap()[3].command, "fx-table info");
}

#[test]
fn a_name_longer_than_the_limit_is_not_looked_up() {
    let world = World::new();
    let long = |len: usize| format!("fx-table {}", "a".repeat(len - 9));
    let answer = run(
        &world,
        &world.anonymous(),
        json!({"node": "agent", "function": long(251)}),
    );
    assert_eq!(
        answer["result"]["content"][0]["text"],
        "Failed to get function info: Function name is longer than 250 bytes"
    );
    assert!(world.asked.lock().unwrap().is_empty());
    run(
        &world,
        &world.anonymous(),
        json!({"node": "agent", "function": long(250)}),
    );
    assert!(!world.asked.lock().unwrap().is_empty());
}

#[test]
fn bad_conditions_run_nothing() {
    let world = World::new();
    let many = vec![json!(["Name", "==", "x"]); 21];
    for conditions in [
        json!([["Name", "~", "x"]]),
        json!([["Name", "=="]]),
        json!([[1, "==", "x"]]),
        json!(many),
    ] {
        let answer = run(
            &world,
            &world.anonymous(),
            json!({"node": "agent", "function": "fx-table", "conditions": conditions}),
        );
        assert_eq!(answer["result"]["isError"], true, "{answer}");
    }
    assert!(world.asked.lock().unwrap().is_empty());
}

#[test]
fn dynamic_configuration_is_refused() {
    let world = World::new();
    let answer = run(
        &world,
        &world.admin(),
        json!({"node": "agent", "function": "config"}),
    );
    assert_eq!(answer["result"]["isError"], true, "{answer}");
    assert!(world.asked.lock().unwrap().is_empty());
}

#[test]
fn an_empty_object_of_selections_is_not_sent() {
    let world = World::new();
    let info = |required: Value| {
        json!({"v": 3, "status": 200, "type": "traces", "has_history": true,
            "accepted_params": ["after", "before", "last"], "required_params": required})
    };
    world.register("fx-traces", &info(json!([])));
    world.register(
        "fx-traces-source",
        &info(
            json!([{"id": "__source", "name": "source", "type": "select",
            "options": [{"id": "all", "name": "all"}]}]),
        ),
    );
    for (function, selections, sent) in [
        ("fx-traces", json!(null), json!(null)),
        (
            "fx-traces-source",
            json!({"__source": "all"}),
            json!({"__source": ["all"]}),
        ),
    ] {
        world.asked.lock().unwrap().clear();
        let answer = run(
            &world,
            &world.admin(),
            json!({"node": "agent", "function": function, "after": -3600, "before": 0,
                "q": "checkout", "selections": selections}),
        );
        let asked = world.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 2, "{answer}");
        assert_eq!(
            asked[1].payload["selections"], sent,
            "{:?}",
            asked[1].payload
        );
    }
}

#[test]
fn an_answer_too_large_to_take_apart_is_refused() {
    let world = World::new();
    let info = json!({"v": 3, "status": 200, "type": "table", "required_params": []});
    let table = |rows: String| {
        format!(
            r#"{{"status":200,"type":"table","columns":{{"A":{{"index":0,"type":"string"}}}},"data":[{rows}]}}"#
        )
    };
    // much text in one value, and many values in little text
    let long = table(format!(r#"["{}"]"#, "x".repeat(17 << 20)));
    let many = table(format!("{}[0]", "[0],".repeat(1_100_000)));
    world.register_large("fx-long", &info, &long);
    world.register_large("fx-many", &info, &many);
    for function in ["fx-long", "fx-many"] {
        let answer = run(
            &world,
            &world.anonymous(),
            json!({"node": "agent", "function": function}),
        );
        assert_eq!(answer["result"]["isError"], true, "{function}");
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.starts_with(&format!(
                "The function '{function}' has run, but its answer of "
            )) && text.contains("'after' and 'before'"),
            "{text:.300}"
        );
    }

    // nor is what a function says of itself
    let info = json!({"v": 3, "status": 200, "type": "table", "required_params": [],
        "help": "x".repeat(17 << 20)});
    world.register("fx-talkative", &info);
    let answer = run(
        &world,
        &world.anonymous(),
        json!({"node": "agent", "function": "fx-talkative"}),
    );
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.starts_with("Failed to get function info: the answer of "),
        "{text:.300}"
    );
}
