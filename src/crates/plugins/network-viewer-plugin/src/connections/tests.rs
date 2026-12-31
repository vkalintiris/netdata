// SPDX-License-Identifier: GPL-3.0-or-later

use std::{collections::HashMap, sync::Arc};

use serde_json::{Value, json};
use user_names::Names;

use super::*;
use crate::{
    cgroup::{Cgroup, Orchestrator, Status},
    ebpf::SocketRates,
    samples::{OWN_NAMESPACE, Sample, sockets},
    schema,
    services::Services,
};

fn some_sockets() -> Vec<Socket> {
    let web = Sample::tcp("web", 10);
    sockets(vec![
        web.listening("[::]:443"),
        web.inbound("[::ffff:10.0.0.1]:443", "[::ffff:10.0.0.7]:5000")
            .measured(1500, 2),
        web.inbound("[::ffff:10.0.0.1]:443", "[::ffff:10.0.0.8]:5000")
            .measured(2500, 3),
        Sample::tcp("", 0)
            .of_user(None)
            .udp()
            .in_namespace(9)
            .outbound("10.0.0.1:7000", "8.8.8.8:53"),
    ])
}

fn answer_with(view: View, sockets: &[Socket]) -> Value {
    let answer = answer_within(view, sockets, &Limits::new(None));
    serde_json::from_slice(&answer.body).unwrap()
}

fn answer_within(view: View, sockets: &[Socket], limits: &Limits<'_>) -> Answer {
    let container = Cgroup {
        status: Status::Known,
        orchestrator: Orchestrator::Docker,
        path: "/docker/01".into(),
        name: "shop".into(),
        labels: Vec::new(),
    };
    let users = Names::with([(1000, "someone")]);
    let cgroups = HashMap::from([(10, Arc::new(container))]);
    let context = row::Context {
        own_namespace: OWN_NAMESPACE,
        users: &users,
        services: &Services::parse("https 443/tcp\ndomain 53/udp"),
        placements: &placements(sockets, &cgroups, &users),
        rates: &SocketRates::default(),
    };
    finish(table(view, &context, sockets, limits))
}

/// A row by the names of its columns.
fn row(answer: &Value, index: usize) -> HashMap<String, Value> {
    let columns = answer["columns"].as_object().unwrap();
    let values = answer["data"][index].as_array().unwrap();
    assert_eq!(columns.len(), values.len());
    let place = |column: &Value| column["index"].as_u64().unwrap() as usize;
    columns
        .iter()
        .map(|(key, column)| (key.clone(), values[place(column)].clone()))
        .collect()
}

fn check(row: &HashMap<String, Value>, expected: &[(&str, Value)]) {
    for (key, value) in expected {
        assert_eq!(&row[*key], value, "{key}");
    }
}

#[test]
fn all_answers_keep_to_the_schema() {
    for view in [View::Detailed, View::Aggregated] {
        for sockets in [some_sockets(), Vec::new()] {
            schema::table().check(&answer_with(view, &sockets));
        }
    }
    let info = finish(Ok(begin()));
    schema::table().check(&serde_json::from_slice(&info.body).unwrap());
}

#[test]
fn each_socket_is_a_row() {
    let answer = answer_with(View::Detailed, &some_sockets());
    assert_eq!(answer["data"].as_array().unwrap().len(), 4);
    let unknown = json!("[unknown]");
    check(
        &row(&answer, 0),
        &[
            ("Direction", json!("listen")),
            ("Protocol", json!("tcp46")),
            ("State", json!("listen")),
            ("LocalIP", json!("*")),
            ("RemoteIP", json!("")),
            ("ContainerName", json!("shop")),
            ("User", json!("someone")),
            ("Portname", json!("https")),
            ("AcceptQueue", json!(2)),
            ("ListenBacklog", json!(128)),
            ("SendQueue", Value::Null),
            ("RTT", Value::Null),
        ],
    );
    check(
        &row(&answer, 1),
        &[
            ("Protocol", json!("tcp6")),
            ("LocalIP", json!("::ffff:10.0.0.1")),
            ("RemoteAddressSpace", json!("private")),
            ("RTT", json!(1.5)),
            ("RecvRTT", json!(3)),
            ("Retrans", json!(2)),
            ("SendQueue", json!(4)),
            ("ReceiveQueue", json!(3)),
            ("Count", json!(1)),
        ],
    );
    check(
        &row(&answer, 3),
        &[
            ("Direction", json!("outbound")),
            ("Protocol", json!("udp4")),
            ("Namespace", json!("container")),
            ("State", json!("stateless")),
            ("PID", json!(0)),
            ("Process", unknown.clone()),
            ("User", unknown),
            ("Portname", json!("domain")),
            ("ServerPort", json!(53)),
            ("CgroupPath", Value::Null),
            ("SendQueue", Value::Null),
        ],
    );
    assert_eq!(answer["columns"]["RTT"]["max"], 2.5);
    assert_eq!(answer["columns"]["ListenBacklog"]["max"], 128);
}

#[test]
fn sockets_that_look_the_same_are_counted() {
    let answer = answer_with(View::Aggregated, &some_sockets());
    assert_eq!(answer["data"].as_array().unwrap().len(), 3);
    // sorted by the names of the processes; no name comes first
    check(
        &row(&answer, 2),
        &[
            ("Direction", json!("inbound")),
            ("ServerIP", json!("::ffff:10.0.0.1")),
            ("ServerPort", json!(443)),
            ("ClientAddressSpace", json!("private")),
            ("RTT", json!(2.5)),
            ("Retrans", json!(5)),
            ("Count", json!(2)),
        ],
    );
    assert_eq!(row(&answer, 0)["ServerIP"], "8.8.8.8");
}

#[test]
fn a_table_without_end_says_what_to_do() {
    let sockets = some_sockets();
    for view in [View::Detailed, View::Aggregated] {
        let answer = answer_within(view, &sockets, &Limits::of_size(1000));
        assert_eq!(answer.status, 413);
        let error: Value = serde_json::from_slice(&answer.body).unwrap();
        schema::table().check(&error);
        let text = error["errorMessage"].as_str().unwrap();
        assert!(text.contains("sockets:aggregated"), "{text}");
        let late = Limits::new(Some(std::time::Duration::ZERO));
        assert_eq!(answer_within(view, &sockets, &late).status, 504);
    }
}
