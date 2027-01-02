// SPDX-License-Identifier: GPL-3.0-or-later
//! What goes over the connection beside samples: labels, identities, paths, models and functions.

use std::{sync::Arc, time::Duration};

use nd_plugin_proto::write;
use nd_stream_proto::handshake::HandshakeReason;
use nd_test::wait_until;
use uuid::Uuid;

use super::run_until_live;
use crate::News;
use crate::send::tests::{
    child::{self, Child, chart, collect, conf},
    parent::Parent,
};

/// Whether a line about the host, or a result of a function, has `what`.
fn heard(parent: &Parent, what: &str) -> bool {
    let seen = parent.seen.lock();
    seen.lines.iter().any(|line| line.contains(what))
}

#[test]
fn the_host_introduces_itself() {
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    child.local.change_labels(|labels| {
        labels.add("role", "test", nd_model::LabelSource::CONFIG);
    });
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    let has = |what: &str| heard(&parent, what);
    wait_until("labels", || has("role") && has("OVERWRITE"));
    wait_until("the interface", || has("_stream_egress_iface"));
    wait_until("the claim id", || {
        has("00000000-0000-0000-0000-00000000004d")
    });
    wait_until("the path", || has("streaming_path"));
    let request = parent.seen.lock().requests[1].clone();
    assert!(
        request.contains(child::KEY) && request.contains(child::LOCAL),
        "{request}"
    );

    let model = b"JSON ML_MODEL\n{\"a\":1}\nJSON_PAYLOAD_END\n";
    let known = &chart.dimensions()[0];
    assert!(child.sender.send_model(&chart, known, model));
    wait_until("the model", || has("MlModel"));
    let unknown = self::chart(&child.local, "b", 1);
    assert!(
        !child
            .sender
            .send_model(&unknown, &unknown.dimensions()[0], model)
    );

    let mut node = Vec::new();
    write::node_id(
        &mut node,
        &Uuid::from_u128(5).to_string(),
        &Uuid::from_u128(6).to_string(),
        "https://example.com",
    );
    parent.send(&node);
    wait_until("the node id is ours", || {
        child.local.node_id.load_full().as_deref() == Some(&Uuid::from_u128(6))
    });
    wait_until("our child hears of it", || {
        let news = child.world.news.lock();
        news.contains(&News::NodeId) && news.contains(&News::Path)
    });
    assert_eq!(
        child.sender.link(&child.local).claim_of_parent(),
        Some(Uuid::from_u128(5))
    );
    let claim = || child.sender.link(&child.local).claim_of_parent();
    let mut unclaimed = Vec::new();
    let nil = Uuid::nil().to_string();
    write::node_id(&mut unclaimed, &nil, &nil, "https://example.org");
    child.world.news.lock().clear();
    parent.send(&unclaimed);
    wait_until("the claim is forgotten", || claim().is_none());
    wait_until("our child hears of that too", || {
        child.world.news.lock().contains(&News::NodeId)
    });
    let node_id = child.local.node_id.load_full();
    assert_eq!(node_id.as_deref(), Some(&Uuid::from_u128(6)));
    parent.send(&node);
    wait_until("it is claimed again", || claim().is_some());
    child.sender.stop(&child.local, HandshakeReason::SHUTDOWN);
    wait_until("the parent is forgotten", || {
        child.sender.link(&child.local).claim_of_parent().is_none()
    });
}

#[test]
fn functions_run_for_the_parent() {
    use nd_functions::{Definition, Invocation, Origin, Provider, Reply, Responder, ResultFormat};
    struct Echo;
    impl Provider for Echo {
        fn start(&self, call: Invocation, responder: Responder) {
            responder.progress(1, 2);
            std::thread::spawn(move || {
                if call.command.contains("wait") {
                    while !call.cancelled.is_cancelled() {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                // the progress goes out before the answer; if it goes with it, this only tests less
                std::thread::sleep(Duration::from_millis(20));
                responder.respond(Reply {
                    status: 200,
                    format: ResultFormat::Json,
                    expires: 0,
                    body: call.command.into_bytes(),
                });
            });
        }
    }
    let parent = Parent::new();
    let child = Child::new(conf(&parent.text()));
    let definition = Definition {
        name: b"echo",
        help: b"says it again",
        tags: b"",
        timeout_s: 10,
        priority: 0,
        version: 0,
        access: Default::default(),
    };
    let functions = &child.world.functions;
    assert!(functions.register(Origin::Plugin, definition, Arc::new(Echo)));
    let chart = chart(&child.local, "a", 1);
    run_until_live(&child, &chart, collect);
    let has = |what: &str| heard(&parent, what);
    wait_until("the function is listed", || has("\"echo\""));
    let call = |id: u128, function: &str| {
        let mut out = Vec::new();
        let call = write::FunctionCall {
            transaction: Uuid::from_u128(id).to_string().into_bytes().leak(),
            timeout_s: 10,
            function: function.as_bytes(),
            access: Default::default(),
            source: b"test",
        };
        write::call_function(&mut out, &call, None);
        parent.send(&out);
    };
    call(1, "echo hello");
    wait_until("the answer", || has("echo hello"));
    wait_until("the progress", || has("FUNCTION_PROGRESS"));
    call(2, "nothing");
    wait_until("no such function", || has("404"));
    call(3, "echo wait");
    wait_until("it runs", || child.world.service.running() == 1);
    let mut cancel = Vec::new();
    write::call_cancel(&mut cancel, Uuid::from_u128(3).to_string().as_bytes());
    parent.send(&cancel);
    wait_until("it was cancelled", || child.world.service.running() == 0);
    // the end of the connection ends the calls of its parent
    call(4, "echo wait");
    wait_until("it runs", || child.world.service.running() == 1);
    child.sender.stop(&child.local, HandshakeReason::SHUTDOWN);
    wait_until("nobody waits for it", || child.world.service.running() == 0);
}
