// SPDX-License-Identifier: GPL-3.0-or-later
//! What goes over a connection beside samples: identities, paths, models and functions.

use nd_test::wait_until;
use std::sync::Arc;

use uuid::Uuid;

use super::super::News;
use super::RAW;
use super::parent::{self, Event, Options, Parent, RawChild};

#[test]
fn identities_go_both_ways() {
    let parent = Parent::new(Options::default());
    *parent.world.claim_id.lock() = Some(Uuid::from_u128(5));
    let mut child = RawChild::accepted(&parent, RAW);
    child.send(&format!("CLAIMED_ID {RAW} {}\n", Uuid::from_u128(9)));
    let claimed = Event::Claimed(Some(Uuid::from_u128(9)));
    wait_until("the claim", || parent.events().contains(&claimed));
    let host = parent.host(RAW).unwrap();
    host.node_id.store(Some(Arc::new(Uuid::from_u128(7))));
    parent.receivers.tell_child(&host, News::NodeId);
    let got = child.expect("cloud.invalid");
    let node_id = format!(
        "NODE_ID '{}' '{}' 'https://cloud.invalid'\n",
        Uuid::from_u128(5),
        Uuid::from_u128(7)
    );
    assert!(got.contains(&node_id), "{got}");

    // Cloud does not know the parent any more
    *parent.world.claim_id.lock() = None;
    host.node_id.store(None);
    parent.receivers.tell_child(&host, News::NodeId);
    let nil = Uuid::nil();
    child.expect(&format!(
        "NODE_ID '{nil}' '{nil}' 'https://cloud.invalid'\n"
    ));

    child.send("JSON STREAM_PATH\n{\"version\":1,\"streaming_path\":[]}\nJSON_PAYLOAD_END\n");
    parent.receivers.tell_child(&host, News::Path);
    let path = child.expect("JSON_PAYLOAD_END");
    assert!(
        path.contains("STREAM_PATH") && path.contains(parent::GUID),
        "{path}"
    );
    child.send("JSON ML_MODEL\n{\"a\":1}\nJSON_PAYLOAD_END\n");
    wait_until("the model", || {
        parent
            .events()
            .iter()
            .any(|event| matches!(event, Event::Model(json) if json.trim() == "{\"a\":1}"))
    });
}

#[test]
fn functions_of_a_child() {
    use nd_functions::{Access, Request};
    let parent = Parent::new(Options::default());
    let mut child = RawChild::accepted(&parent, RAW);
    child.send("FUNCTION GLOBAL \"echo\" 10 \"help\" \"top\" \"0xFFFF\" 100 1\n");
    let host = parent.host(RAW).unwrap();
    let functions = parent.world.functions(&host);
    wait_until("the function", || functions.available("echo"));
    let transaction = Uuid::from_u128(42);
    let world = parent.world.clone();
    let start = |transaction: Uuid| {
        let (world, functions) = (world.clone(), functions.clone());
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(world.service().call(
                &functions,
                Request {
                    command: b"echo a b",
                    access: Access(u32::MAX),
                    transaction: Some(transaction),
                    timeout_s: 60,
                    ..Request::default()
                },
                &(),
            ))
        })
    };
    let call = start(transaction);
    let text = child.expect("echo a b");
    let id = transaction.simple().to_string();
    let written = if text.contains(&id) {
        id
    } else {
        transaction.to_string()
    };
    assert!(text.contains(&written), "{text}");
    child.send(&format!("FUNCTION_PROGRESS '{written}' 1 2\n"));
    // a line of a result may be longer than any other line
    // and lines that look like the protocol are only text
    let body = format!("{}\nREND\nCHART_DEFINITION_END 1 1 1", "x".repeat(200_000));
    child.send(&format!(
        "FUNCTION_RESULT_BEGIN \"{written}\" 200 text/plain 0\n{body}\nFUNCTION_RESULT_END\n"
    ));
    let reply = call.join().unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.body.trim_ascii_end(), body.as_bytes());
    let connection = parent.receivers.status(&host).unwrap().connection.unwrap();
    assert_eq!(connection.replication_answers, 0);

    let call = start(Uuid::from_u128(43));
    child.expect("echo a b");
    assert!(world.service().cancel(Uuid::from_u128(43)));
    child.expect("CANCEL");
    assert_ne!(call.join().unwrap().status, 200);

    let call = start(Uuid::from_u128(44));
    child.expect("echo a b");
    drop(child);
    assert_ne!(call.join().unwrap().status, 200);
    wait_until("the function is not available", || {
        !functions.available("echo")
    });
}
