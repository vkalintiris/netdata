// SPDX-License-Identifier: GPL-3.0-or-later
//! Whole answers.

use std::{collections::HashMap, sync::Arc};

use serde_json::Value;
use user_names::Names;

use super::*;
use crate::{
    cgroup::{Cgroup, Orchestrator, Status},
    samples::{OWN_NAMESPACE, Sample, sockets},
    schema, system,
};

fn host() -> Host {
    Host {
        name: "box".into(),
        machine_guid: "aa-bb".into(),
    }
}

fn some_sockets() -> Vec<Socket> {
    let web = Sample::tcp("nginx", 10);
    let client = Sample::tcp("curl", 20);
    sockets(vec![
        web.listening("[::]:443"),
        web.inbound("[::ffff:192.0.2.1]:443", "[::ffff:198.51.100.7]:5000")
            .measured(1500, 2),
        web.local_inbound("127.0.0.1:443", "127.0.0.1:6000"),
        client.local_outbound("127.0.0.1:6000", "127.0.0.1:443"),
        client.udp().outbound("192.0.2.1:7000", "203.0.113.53:53"),
        Sample::tcp("", 0)
            .of_user(None)
            .inbound("192.0.2.1:22", "198.51.100.7:5001"),
    ])
}

fn container() -> Cgroup {
    Cgroup {
        status: Status::Known,
        orchestrator: Orchestrator::Docker,
        path: "/system.slice/docker-0123.scope".into(),
        name: "web".into(),
        labels: vec![
            ("image".into(), "nginx:1".into()),
            ("team".into(), "blue".into()),
            ("secret".into(), "x".into()),
        ],
    }
}

fn answer_to(sockets: &[Socket], words: &[&str]) -> Value {
    let words: Vec<_> = words.iter().map(|word| (*word).to_owned()).collect();
    let options = Options::parse(&words, None).unwrap();
    let cgroups = HashMap::from([(10, Arc::new(container()))]);
    let users = Names::with([(1000, "someone")]);
    let found = Found {
        sockets,
        own_namespace: OWN_NAMESPACE,
        placements: placements(sockets, &cgroups, &users),
        cgroups,
        host: &host(),
        users: &users,
        at: 1_700_000_000_123_456,
    };
    let json = render(&found, &options, &Limits::new(None)).unwrap();
    serde_json::from_slice(&json).unwrap()
}

/// The tables in an answer, with where they are.
fn tables<'a>(value: &'a Value, at: &str, found: &mut Vec<(String, &'a Value)>) {
    if let Value::Object(members) = value {
        if members.contains_key("rows") && members.contains_key("columns") {
            found.push((at.to_owned(), value));
            return;
        }
        for (key, value) in members {
            tables(value, &format!("{at}/{key}"), found);
        }
    }
}

/// What the schema cannot say: columns are as long as the table, references exist, and only some values are null.
fn check_tables(data: &Value) {
    let actors = data["actors"]["rows"].as_u64().unwrap();
    let links = data["links"]["rows"].as_u64().unwrap();
    let mut found = Vec::new();
    tables(data, "", &mut found);
    assert!(found.len() >= 8);
    for (at, table) in found {
        let rows = table["rows"].as_u64().unwrap();
        let columns = table["columns"].as_array().unwrap();
        let values = table["values"].as_array().unwrap();
        assert_eq!(columns.len(), values.len(), "{at}");
        for (column, values) in columns.iter().zip(values) {
            let id = &column["id"];
            let all: Vec<&Value> = match values["codec"].as_str().unwrap() {
                "const" => vec![&values["value"]; rows as usize],
                "values" => values["values"].as_array().unwrap().iter().collect(),
                _ => {
                    let indexes = values["indexes"].as_array().unwrap();
                    let one = |index: &Value| &values["values"][index.as_u64().unwrap() as usize];
                    indexes.iter().map(one).collect()
                }
            };
            assert_eq!(all.len() as u64, rows, "{at} {id}");
            let limit = match column["type"].as_str().unwrap() {
                "actor_ref" => actors,
                "link_ref" => links,
                _ => u64::MAX,
            };
            for value in all {
                assert!(!value.is_null() || column["nullable"] == true, "{at} {id}");
                assert!(
                    value.as_u64().is_none_or(|value| value < limit),
                    "{at} {id}"
                );
            }
        }
    }
}

#[test]
fn all_answers_keep_to_the_schema() {
    let schema = schema::topology();
    let sockets = some_sockets();
    for grouping in ["process_name", "pid", "container"] {
        for mode in ["aggregated", "detailed"] {
            let grouping_word = format!("group_by:{grouping}");
            let words = [&*grouping_word, mode, "labels:image|team"];
            for sockets in [&sockets[..], &[]] {
                let answer = answer_to(sockets, &words);
                schema.check(&answer);
                let data = &answer["data"];
                check_tables(data);
                assert_eq!(data["view"]["scope"], grouping);
                assert_eq!(data["view"]["mode"], mode);
                assert_eq!(data["collected_at"], "2023-11-14T22:13:20.123456Z");
            }
        }
    }
}

#[test]
fn the_description_has_no_graph() {
    let limits = Limits::new(None);
    let json = limits.write(&Envelope::new(None)).unwrap();
    let answer: Value = serde_json::from_slice(&json).unwrap();
    // the schema of topologies is for graphs only
    schema::table().check(&answer);
    assert!(answer.get("data").is_none());
}

/// Every column that a type or a section names must be there.
#[test]
fn sections_show_what_the_tables_have() {
    for mode in ["aggregated", "detailed"] {
        let answer = answer_to(&some_sockets(), &[mode]);
        let types = &answer["data"]["types"];
        let ids = |columns: &Value| -> Vec<String> {
            let columns = columns.as_array().unwrap();
            let ids = columns.iter().map(|one| one["id"].as_str().unwrap().into());
            ids.collect()
        };
        let actors = ids(&answer["data"]["actors"]["columns"]);
        for (kind, actor) in types["actor_types"].as_object().unwrap() {
            for column in actor["search"]["columns"].as_array().unwrap() {
                assert!(
                    actors.contains(&column.as_str().unwrap().into()),
                    "{kind} {column}"
                );
            }
            let sections = &actor["presentation"]["modal"]["sections"];
            for section in sections.as_array().unwrap() {
                let source = &section["source"];
                let columns = match source["kind"].as_str().unwrap() {
                    "links" => ids(&answer["data"]["links"]["columns"]),
                    "evidence" => ids(&types["evidence_types"]["socket"]["columns"]),
                    _ => ids(&types["table_types"][source["table"].as_str().unwrap()]["columns"]),
                };
                for column in section["columns"].as_array().unwrap() {
                    for (key, name) in column["projection"].as_object().unwrap() {
                        let is_there = columns.contains(&name.as_str().unwrap().into());
                        assert!(key == "kind" || is_there, "{kind} {name}");
                    }
                }
            }
        }
    }
}

#[test]
fn labels_of_containers_are_only_those_asked_for() {
    let answer = answer_to(&some_sockets(), &["group_by:container", "labels:te*"]);
    let types = &answer["data"]["types"]["actor_types"];
    let keys = |kind: &str| {
        types[kind]["search"]["label_keys"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(keys("docker_container").last().unwrap(), "team");
    assert_eq!(keys("docker_container").len(), 24);
    assert_eq!(keys("vm").len(), 23);
    let text = answer.to_string();
    assert!(text.contains("blue") && !text.contains("secret"));
}

#[test]
fn a_late_answer_is_an_error() {
    let found = Found {
        sockets: &some_sockets(),
        own_namespace: OWN_NAMESPACE,
        placements: HashMap::new(),
        cgroups: HashMap::new(),
        host: &host(),
        users: &Names::with([]),
        at: 0,
    };
    let options = Options::parse(&[], None).unwrap();
    let limits = Limits::new(Some(std::time::Duration::ZERO));
    let answer = finish(render(&found, &options, &limits));
    assert_eq!(answer.status, 504);
    schema::table().check(&serde_json::from_slice(&answer.body).unwrap());
}

#[test]
fn what_the_system_does_not_measure_is_nowhere() {
    for mode in ["aggregated", "detailed"] {
        let answer = answer_to(&some_sockets(), &[mode]).to_string();
        for name in ["retransmissions", "rtt_ms_max", "recv_rtt_ms_max"] {
            assert_eq!(answer.contains(name), system::TCP_MEASURED, "{mode} {name}");
        }
    }
}
