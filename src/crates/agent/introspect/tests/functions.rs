// SPDX-License-Identifier: GPL-3.0-or-later
//! The three functions on a small tree of agents. `fixtures/c-*.json` are answers of the C daemon (a parent with a child,
//! a virtual node and a child that left) without their data.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::*;
use nd_functions::{Access, Functions, Request, access_from_name};
use nd_introspect::{Function, register};
use serde_json::{Value, json};

/// Everything but the data and what follows from them, as the fixtures have it.
fn shape(mut answer: Value) -> Value {
    let top = answer.as_object_mut().unwrap();
    top.remove("expires");
    top.remove("hostname");
    if top["type"] == "table" {
        top.remove("data");
        if let Some(columns) = top.get_mut("columns") {
            for column in columns.as_object_mut().unwrap().values_mut() {
                column.as_object_mut().unwrap().remove("max");
            }
        }
    } else if let Some(data) = top.remove("data") {
        for key in [
            "types",
            "presentation",
            "view",
            "schema_version",
            "dictionaries",
        ] {
            top.insert(key.into(), data[key].clone());
        }
        let types = top.get_mut("types").unwrap()["actor_types"]
            .as_object_mut()
            .unwrap();
        for kind in types.values_mut() {
            kind["search"]["label_keys"] = json!([]);
        }
        let of = |tables: &Value| -> Value {
            let all = tables.as_object().unwrap().iter();
            all.map(|(name, t)| (name.clone(), json!([t["type"], t["table"]["columns"]])))
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        let columns = json!({
            "actors": data["actors"]["columns"],
            "links": data["links"]["columns"],
            "evidence": of(&data["evidence"]),
            "tables": of(&data["tables"]["actor"]),
        });
        top.insert("cols".into(), columns);
    }
    answer
}

#[test]
fn everything_but_the_data_is_as_in_c() {
    let world = World::new();
    let cases = [
        (
            Function::Streaming,
            "netdata-streaming",
            include_str!("fixtures/c-streaming.json"),
        ),
        (
            Function::Topology,
            "topology:streaming",
            include_str!("fixtures/c-topology.json"),
        ),
        (
            Function::Topology,
            "topology:streaming info",
            include_str!("fixtures/c-info.json"),
        ),
        (
            Function::Cardinality,
            "netdata-metrics-cardinality",
            include_str!("fixtures/c-card.json"),
        ),
        (
            Function::Cardinality,
            "netdata-metrics-cardinality group:by-node",
            include_str!("fixtures/c-cardnodes.json"),
        ),
    ];
    for (function, command, c) in cases {
        let c: Value = serde_json::from_str(c).unwrap();
        let mut ours = shape(world.ask(function, command));
        if function == Function::Streaming {
            // only ours, after all of C
            let columns = ours["columns"].as_object_mut().unwrap();
            let added = columns.remove("InRefused").unwrap();
            assert_eq!(added["index"], columns.len());
        }
        assert_eq!(ours, c, "{command}");
    }
}

/// The rows of a table by their first cell, each cell by the name of its column.
fn rows(answer: &Value) -> BTreeMap<String, BTreeMap<String, Value>> {
    let columns = answer["columns"].as_object().unwrap();
    let data = answer["data"].as_array().unwrap();
    data.iter()
        .map(|row| {
            let cells = columns.iter().map(|(name, c)| {
                let at = c["index"].as_u64().unwrap() as usize;
                (name.clone(), row[at].clone())
            });
            (row[0].as_str().unwrap().into(), cells.collect())
        })
        .collect()
}

#[track_caller]
fn assert_cells(row: &BTreeMap<String, Value>, expected: Value) {
    for (column, value) in expected.as_object().unwrap() {
        assert_eq!(&row[column], value, "{column} of {:?}", row.get("Node"));
    }
}

#[test]
fn the_streaming_table_says_how_each_node_streams() {
    let world = World::new();
    let answer = world.ask(Function::Streaming, "netdata-streaming");
    assert_eq!(answer["expires"], NOW + 10);
    let all = rows(&answer);
    assert_eq!(all.len(), 4);
    assert_cells(
        &all["parent"],
        json!({
            "rowOptions": {"severity": "normal"}, "InStatus": "online", "InReason": "LOCALHOST", "InHops": 0,
            "InLocalIP": "localhost", "OutStatus": "online", "OutReason": "CONNECTED", "OutHops": 1,
            "OutLocalIP": "192.0.2.1", "OutRemotePort": 19999, "OutCompression": "COMPRESSED",
            "OutTrafficData": 100, "InRefused": null, "dbMetrics": 3, "dbInstances": 1, "dbContexts": 1, "MlStatus": "disabled",
            "MlNormal": null, "MachineGUID": PARENT, "NodeID": null,
        }),
    );
    assert_cells(
        &all["child"],
        json!({
            "InStatus": "online", "InReason": "CONNECTED", "InHops": 1, "InSSL": "SSL", "InConnections": 1,
            "InReplCompletion": 100, "OutHops": 2, "CollectedMetrics": 2, "InRefused": 7,
        }),
    );
    assert_cells(
        &all["gone"],
        json!({
            "rowOptions": {"severity": "critical"}, "InStatus": "offline",
            "InReason": "DISCONNECTED SOCKET CLOSED BY REMOTE END", "OutStatus": "offline",
            "OutLocalIP": "not connected", "OutCompression": "UNCOMPRESSED", "dbMetrics": 2,
            "CollectedMetrics": 0, "InRefused": 0,
        }),
    );
}

/// The rows of a columnar table.
fn records(table: &Value) -> Vec<BTreeMap<String, Value>> {
    let columns = table["columns"].as_array().unwrap();
    (0..table["rows"].as_u64().unwrap() as usize)
        .map(|row| {
            columns
                .iter()
                .enumerate()
                .map(|(at, c)| {
                    let value = table["values"][at]["values"][row].clone();
                    (c["id"].as_str().unwrap().into(), value)
                })
                .collect()
        })
        .collect()
}

#[test]
fn the_topology_links_each_node_to_the_agent_above_it() {
    let world = World::new();
    let answer = world.ask(Function::Topology, "topology:streaming");
    assert_eq!(answer["expires"], NOW + 10);
    let data = &answer["data"];
    assert_eq!(data["producer"]["machine_guid"], PARENT);
    assert_eq!(data["collected_at"], "2023-11-14T22:15:00Z");

    let actors = records(&data["actors"]);
    let names: Vec<&str> = actors
        .iter()
        .map(|a| a["hostname"].as_str().unwrap())
        .collect();
    // the agent above is only known from the paths
    assert_eq!(names, ["parent", "child", "vnode", "gone", "above"]);
    let kinds: Vec<&Value> = actors.iter().map(|a| &a["type"]).collect();
    assert_eq!(kinds, ["parent", "child", "vnode", "child", "parent"]);
    assert_cells(
        &actors[0],
        json!({
            "id": format!("netdata-machine-guid:{PARENT}"), "child_count": 1, "retained_node_count": 4,
            "health_critical": 1, "health_status": "online", "os_name": "Fixture",
        }),
    );

    let links: BTreeSet<(u64, u64, String)> = records(&data["links"])
        .iter()
        .map(|l| {
            let at = |key: &str| l[key].as_u64().unwrap();
            (
                at("src_actor"),
                at("dst_actor"),
                l["type"].as_str().unwrap().into(),
            )
        })
        .collect();
    let expected = [
        (1, 0, "streaming"),
        (2, 0, "virtual"),
        (3, 0, "stale"),
        (0, 4, "streaming"),
    ];
    assert_eq!(links, expected.map(|(a, b, k)| (a, b, k.to_owned())).into());
    assert_eq!(data["evidence"]["streaming_link"]["table"]["rows"], 2);
    assert_eq!(data["stats"]["links"], 4);

    let tables = &data["tables"]["actor"];
    let inbound = records(&tables["inbound"]["table"]);
    let children: BTreeSet<u64> = inbound
        .iter()
        .filter(|r| r["parent_actor"] == 0)
        .map(|r| r["child_actor"].as_u64().unwrap())
        .collect();
    assert_eq!(children, [1, 2, 3].into());
    let outbound = records(&tables["outbound"]["table"]);
    let hops: Vec<(u64, u64)> = outbound
        .iter()
        .map(|r| {
            (
                r["node_actor"].as_u64().unwrap(),
                r["hops"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(hops, [(0, 1), (1, 2), (2, 2)]);
    // a path that does not end here gets this agent added; a node without a path has itself only
    let path = records(&tables["stream_path"]["table"]);
    let of = |actor: u64| -> Vec<u64> {
        let rows = path.iter().filter(|r| r["actor"] == actor);
        rows.map(|r| r["path_actor"].as_u64().unwrap()).collect()
    };
    assert_eq!(of(0), [0, 4]);
    assert_eq!(of(1), [1, 0, 4]);
    assert_eq!(of(3), [3]);
    assert_eq!(tables["retention"]["table"]["rows"], 4);
}

#[test]
fn metrics_are_counted_by_context_and_by_node() {
    let world = World::new();
    let all = rows(&world.ask(Function::Cardinality, "netdata-metrics-cardinality"));
    assert_eq!(all.len(), 3);
    assert_cells(
        &all["fix.load"],
        json!({"All Nodes": 2, "All Instances": 2, "All Dimensions": 5, "Old Dimensions": 0}),
    );
    assert_cells(
        &all["fix.other"],
        json!({"Curr. Nodes": 0, "Old Nodes": 1, "Old Instances": 1, "Old Dimensions": 2,
               "Ephemeral Dimensions": 100, "Old Dimensions %": 100}),
    );
    let nodes = rows(&world.ask(
        Function::Cardinality,
        "netdata-metrics-cardinality group:by-node",
    ));
    assert_eq!(nodes.len(), 4);
    assert_cells(
        &nodes["gone"],
        json!({"All Dimensions": 2, "Curr. Dimensions": 0}),
    );
}

#[test]
fn a_cancelled_question_stops() {
    let world = World::new();
    for function in Function::ALL {
        let answer = world.agent.answer(function, function.name(), 0, &|| true);
        assert!(answer.is_err(), "{}", function.name());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn registered_functions_answer_those_who_may_ask() {
    let world = World::new();
    let service = Functions::default();
    let host = service.host(());
    assert!(register(&world.agent, &host));
    for function in Function::ALL {
        let ask = |access| Request {
            command: function.name().as_bytes(),
            access,
            ..Request::default()
        };
        let of = |name| access_from_name(name).0;
        let signed =
            of("signed-in") | of("same-space") | of("sensitive-data") | of("anonymous-data");
        let reply = service.call(&host, ask(Access(signed)), &()).await;
        assert_eq!(reply.status, 200, "{}", function.name());
        let anonymous = service
            .call(&host, ask(access_from_name("anonymous-data")), &())
            .await;
        let expected = if function == Function::Cardinality {
            200
        } else {
            412
        };
        assert_eq!(anonymous.status, expected, "{}", function.name());
        assert_eq!(service.call(&host, ask(Access(0)), &()).await.status, 412);
    }
}
