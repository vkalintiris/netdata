// SPDX-License-Identifier: GPL-3.0-or-later
//! Arguments of other types, the limits of the schemas, and the examples of the help texts.

use serde_json::{Value, json};

use super::world::World;
use crate::Hooks;

fn ask(world: &World, message: &Value) -> Value {
    let answer = world
        .server
        .message(
            &world.anonymous(),
            message.to_string().as_bytes(),
            &Hooks::default(),
        )
        .unwrap();
    serde_json::from_str(&answer).unwrap()
}

fn call(world: &World, tool: &str, arguments: &Value) -> Value {
    ask(
        world,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}}),
    )
}

/// The result of a call that the tool has taken.
fn taken(world: &World, tool: &str, arguments: Value) -> Value {
    let answer = call(world, tool, &arguments);
    assert!(
        answer["result"].is_object() && answer["result"]["isError"].is_null(),
        "{tool} {arguments}: {answer}"
    );
    answer["result"].clone()
}

/// What the tool says it will not take.
fn refused(world: &World, tool: &str, arguments: Value) -> String {
    let answer = call(world, tool, &arguments);
    assert_eq!(
        answer["result"]["isError"], true,
        "{tool} {arguments}: {answer}"
    );
    answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn a_value_of_another_type_is_taken_for_what_it_means() {
    let world = World::new();
    for (tool, sent, meant) in [
        (
            "list_metrics",
            json!({"cardinality_limit": "2"}),
            json!({"cardinality_limit": 2}),
        ),
        (
            "list_metrics",
            json!({"cardinality_limit": 2.0}),
            json!({"cardinality_limit": 2}),
        ),
        (
            "list_metrics",
            json!({"metrics": ["disk.io", "system.cpu"]}),
            json!({"metrics": "disk.io|system.cpu"}),
        ),
        (
            "list_metrics",
            json!({"nodes": "child-b"}),
            json!({"nodes": ["child-b"]}),
        ),
        (
            "list_metrics",
            json!({"nodes": "[\"child-b\"]"}),
            json!({"nodes": ["child-b"]}),
        ),
        (
            "list_nodes",
            json!({"nodes": ["child*"]}),
            json!({"nodes": "child*"}),
        ),
        (
            "get_metrics_details",
            json!({"metrics": "disk.io"}),
            json!({"metrics": ["disk.io"]}),
        ),
        (
            "list_alert_transitions",
            json!({"status": "CRITICAL"}),
            json!({"status": ["CRITICAL"]}),
        ),
    ] {
        assert_eq!(
            taken(&world, tool, sent.clone()),
            taken(&world, tool, meant),
            "{tool} {sent}"
        );
    }
}

#[test]
fn a_value_that_cannot_be_read_is_named_with_its_type() {
    let world = World::new();
    for (tool, arguments, says) in [
        (
            "list_metrics",
            json!({"cardinality_limit": "two"}),
            "'cardinality_limit' parameter must be an integer, not a string",
        ),
        (
            "list_metrics",
            json!({"cardinality_limit": 2.5}),
            "'cardinality_limit' parameter must be an integer, not a number",
        ),
        (
            "list_metrics",
            json!({"q": {}}),
            "'q' parameter must be a string, not an object",
        ),
        (
            "list_metrics",
            json!({"after": true}),
            "'after' parameter must be a number or a string, not a boolean",
        ),
        (
            "list_metrics",
            json!({"after": "yesterday-ish"}),
            "'after' parameter must be a timestamp",
        ),
        (
            "query_metrics",
            json!({"metric": 5}),
            "'metric' parameter must be a string, not a number",
        ),
        (
            "execute_function",
            json!({"conditions": {"a": 1}}),
            "'conditions' parameter must be an array of arrays, not an object",
        ),
        (
            "query_metrics",
            json!({"group_by": ["dimension", "nodes"]}),
            "Invalid value \"nodes\" for parameter 'group_by'",
        ),
        (
            "find_correlated_metrics",
            json!({"method": "ks"}),
            "Invalid value \"ks\" for parameter 'method'",
        ),
        (
            "list_alert_transitions",
            json!({"status": ["critical"]}),
            "Invalid value \"critical\" for parameter 'status'",
        ),
        (
            "list_metrics",
            json!({"cardinality_limit": 501}),
            "cardinality_limit must be between 1 and 500",
        ),
        (
            "find_anomalous_metrics",
            json!({"cardinality_limit": 29}),
            "cardinality_limit must be between 30 and 500",
        ),
        (
            "query_metrics",
            json!({"cardinality_limit": 1001}),
            "cardinality_limit must be between 1 and 1000",
        ),
    ] {
        let text = refused(&world, tool, arguments);
        assert!(text.contains(says), "{text}");
    }
}

/// The first block of JSON in a text.
fn example(text: &str) -> Value {
    let (_, rest) = text.split_once("```json\n").unwrap();
    let (block, _) = rest.split_once("\n```").unwrap();
    serde_json::from_str(block).unwrap_or_else(|error| panic!("{error}: {block}"))
}

/// Whether the help of a parameter shows `shown`.
fn shows(tool: &str, parameter: &str, shown: &str) -> bool {
    let list = crate::tools::list();
    let tool = list.as_array().unwrap().iter().find(|t| t["name"] == tool);
    let schema = &tool.unwrap()["inputSchema"]["properties"][parameter];
    std::iter::once(schema)
        .chain(schema["anyOf"].as_array().into_iter().flatten())
        .filter_map(|schema| schema["description"].as_str())
        .any(|description| description.contains(shown))
}

/// Every example that the help of a parameter shows is a value that the tool takes.
#[test]
fn the_examples_of_the_parameters_are_accepted() {
    let world = World::new();
    let base = |tool: &str| match tool {
        "get_metrics_details" => json!({"metrics": ["disk.io"]}),
        "list_functions" => json!({"nodes": ["agent"]}),
        "list_alert_transitions" => json!({"status": ["CRITICAL"]}),
        "execute_function" => json!({"node": "agent", "function": "fx-table"}),
        "query_metrics" => {
            json!({"metric": "disk.io", "dimensions": ["reads"], "nodes": ["child-a"],
            "after": -600, "before": 0, "points": 3, "time_group": "average",
            "aggregation": "sum", "cardinality_limit": 10, "group_by": ["dimension"],
            "group_by_label": "k"})
        }
        _ => json!({}),
    };
    // (tool, parameter, the value as the text shows it)
    let strings = [
        ("list_metrics", "metrics", "'system.*'"),
        ("list_metrics", "metrics", "'*cpu*|*memory*'"),
        ("list_metrics", "metrics", "'disk.*|net.*|system.*'"),
        ("list_metrics", "q", "'memory|pressure'"),
        ("list_metrics", "q", "'cpu|load|system'"),
        ("list_metrics", "after", "\"2024-01-15T10:30:00Z\""),
        ("list_metrics", "after", "\"2024-01-15T10:30:00-05:00\""),
        ("list_metrics", "after", "\"-7d\""),
        ("list_metrics", "after", "\"-2h\""),
        ("list_metrics", "after", "\"-30m\""),
        ("list_metrics", "after", "\"7 days ago\""),
        ("list_metrics", "before", "\"now\""),
        ("list_nodes", "nodes", "'node1|node2'"),
        ("list_nodes", "nodes", "'*web*'"),
        ("list_nodes", "nodes", "'prod-*'"),
        ("list_nodes", "nodes", "'*db*|*cache*'"),
        ("execute_function", "q", "'*fail*|*error*|*systemd*'"),
        ("query_metrics", "options", "'absolute percentage'"),
        ("list_raised_alerts", "alerts", "'disk_*'"),
        ("list_raised_alerts", "alerts", "'*cpu*|*memory*'"),
        ("list_raised_alerts", "alerts", "'health.*'"),
    ];
    for (tool, parameter, shown) in strings {
        assert!(shows(tool, parameter, shown), "{tool} {parameter} {shown}");
        let mut arguments = base(tool);
        arguments[parameter] = shown[1..shown.len() - 1].into();
        taken(&world, tool, arguments);
    }
    // (tool, parameter, JSON as the text shows it)
    let values = [
        ("list_metrics", "after", "1705318200"),
        ("list_metrics", "after", "-3600"),
        ("list_metrics", "nodes", r#"["node1", "node2"]"#),
        (
            "list_metrics",
            "nodes",
            r#"["web-server-01", "db-server-01"]"#,
        ),
        (
            "get_metrics_details",
            "metrics",
            r#"["system.cpu", "system.load", "system.ram"]"#,
        ),
        ("list_nodes", "metrics", r#"["system.cpu", "system.load"]"#),
        ("list_nodes", "metrics", r#"["disk.io", "disk.space"]"#),
        ("list_functions", "nodes", r#"["node1", "node2"]"#),
        (
            "execute_function",
            "selections",
            r#"{"param1": "single_value", "param2": ["value1", "value2"]}"#,
        ),
        ("query_metrics", "dimensions", r#"["read", "write"]"#),
        (
            "query_metrics",
            "dimensions",
            r#"["used", "free", "cached"]"#,
        ),
        (
            "query_metrics",
            "labels",
            r#"{"disk_type": ["ssd", "nvme"], "mount_point": ["/"]}"#,
        ),
        (
            "query_metrics",
            "instances",
            r#"["instance1", "instance2", "instance3"]"#,
        ),
        ("query_metrics", "nodes", r#"["node1", "node2", "node3"]"#),
        ("query_metrics", "group_by", r#"["dimension", "label"]"#),
        (
            "find_correlated_metrics",
            "metrics",
            "['system.cpu', 'disk.io', 'mysql.queries']",
        ),
        (
            "find_correlated_metrics",
            "nodes",
            "['web-server-1', 'database-primary']",
        ),
        (
            "find_correlated_metrics",
            "instances",
            "['eth0', 'sda', 'production_db']",
        ),
        (
            "find_correlated_metrics",
            "dimensions",
            "['user', 'writes', 'slow_queries']",
        ),
        (
            "find_correlated_metrics",
            "labels",
            r#"{"disk_type": ["ssd", "nvme"], "mount_point": ["/"]}"#,
        ),
        (
            "list_raised_alerts",
            "metrics",
            r#"["system.cpu", "disk.space"]"#,
        ),
        (
            "list_raised_alerts",
            "metrics",
            r#"["mysql.queries", "redis.memory"]"#,
        ),
        (
            "list_alert_transitions",
            "alerts",
            r#"["disk_space_usage", "cpu_iowait", "ram_in_use"]"#,
        ),
        (
            "list_alert_transitions",
            "nodes",
            r#"["web-server-01", "db-server-01"]"#,
        ),
        (
            "list_alert_transitions",
            "status",
            r#"["CRITICAL", "WARNING"]"#,
        ),
        (
            "list_alert_transitions",
            "classifications",
            r#"["Errors", "Latency", "Utilization"]"#,
        ),
        (
            "list_alert_transitions",
            "types",
            r#"["System", "Web Server", "Database"]"#,
        ),
        (
            "list_alert_transitions",
            "components",
            r#"["Network", "Disk", "Memory"]"#,
        ),
        (
            "list_alert_transitions",
            "roles",
            r#"["sysadmin", "webmaster", "dba"]"#,
        ),
    ];
    for (tool, parameter, shown) in values {
        assert!(shows(tool, parameter, shown), "{tool} {parameter} {shown}");
        let mut arguments = base(tool);
        arguments[parameter] = serde_json::from_str(&shown.replace('\'', "\"")).unwrap();
        // a name that the agent does not have is no fault of the form
        let answer = call(&world, tool, &arguments);
        let text = answer["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            answer["result"]["isError"].is_null() || !text.contains("parameter"),
            "{tool} {arguments}: {answer}"
        );
    }
}

#[test]
fn the_examples_of_the_answers_are_accepted() {
    let world = World::new();
    for (function, text) in [
        ("fx-table", include_str!("../tools/function/table.txt")),
        ("fx-logs", include_str!("../tools/function/history.txt")),
    ] {
        let mut arguments = example(text);
        arguments["node"] = "agent".into();
        arguments["function"] = function.into();
        taken(&world, "execute_function", arguments);
    }

    // the call that a function which wants selections shows
    let asked = json!({"node": "agent", "function": "fx-required"});
    let answer = call(&world, "execute_function", &asked);
    let text = answer["result"]["content"][0]["text"].as_str().unwrap();
    let mut arguments = example(text);
    arguments["node"] = "agent".into();
    arguments["function"] = "fx-required".into();
    taken(&world, "execute_function", arguments);
}
