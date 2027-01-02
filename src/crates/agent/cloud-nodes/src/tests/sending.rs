// SPDX-License-Identifier: GPL-3.0-or-later

use nd_test::wait_until;

use super::*;

#[test]
fn a_full_buffer_delays_and_loses_nothing() {
    let world = World::known(claim(1));
    *world.wire.refuses.lock() = Some(SendError::Busy);
    let child = world.child(2);
    child.node_id.store(Some(Arc::new(id(2))));
    world.pass_time(30_000);
    assert_eq!(world.take(), []);
    *world.wire.refuses.lock() = None;
    world.pass_time(2000);
    let sent = world.take();
    assert!(sent.contains(&state(id(2), true)));
    assert!(sent.iter().any(|sent| matches!(sent, Sent::Info { .. })));
}

#[test]
fn the_command_of_the_user_and_the_ping_timeout_send_the_state() {
    let world = World::known(claim(1));
    let answer = world.nodes.update_node_info();
    assert_eq!(answer, "Node info update scheduled for \"here\"");
    world.pass_time(1000);
    assert_eq!(world.states().len(), 1);

    world.disconnect();
    let answer = world.nodes.update_node_info();
    assert_eq!(answer, "Agent is not connected to Netdata Cloud");
    world.connect();
    world.pass_time(5000);
    assert_eq!(world.states(), []);
    world.disconnect();
    world.wire.link.lock().after_ping_timeout = true;
    world.connect();
    world.pass_time(1000);
    assert_eq!(world.states().len(), 1);
}

#[test]
fn a_thousand_nodes_do_not_send_all_at_once() {
    let world = World::known(claim(1));
    let children: Vec<_> = (2..1002).map(|number| world.child(number)).collect();
    for (child, number) in children.iter().zip(2..) {
        child.node_id.store(Some(Arc::new(id(number))));
    }
    world.pass_time(400);
    assert_eq!(world.states().len(), 1000);
    for number in 2..1002 {
        world.check(claim(1), id(number), 5);
    }
    // once a second a part of them, so that not all answer at once
    assert!(world.contexts.checks.lock().len() < 200);
    world.pass_time(30_000);
    assert_eq!(world.contexts.checks.lock().len(), 1000);
    world.take();
    let mut manifests = 0;
    for _ in 0..40 {
        world.pass_time(1000);
        let sent = world.take();
        let now = sent.iter().filter(|s| matches!(s, Sent::Manifest(..)));
        let now = now.count();
        assert!(now <= 40, "{now} manifests in a second");
        manifests += now;
    }
    world.pass_time(60_000);
    let rest = world.take();
    let rest = rest.iter().filter(|s| matches!(s, Sent::Manifest(..)));
    assert_eq!(manifests + rest.count(), 1000);
}

struct NoQueries;

impl nd_cloud::QueryExecutor for NoQueries {
    fn execute(&self, _: &[u8], _: &nd_cloud::QueryControl) -> nd_cloud::HttpReply {
        nd_cloud::HttpReply::default()
    }
}

#[test]
fn a_panic_over_one_message_does_not_end_the_thread() {
    let world = World::known(claim(1));
    let directory = tempfile::tempdir().unwrap();
    let config = nd_cloud::Config::new(
        directory.path().join("lib"),
        directory.path().join("etc"),
        LOCAL.to_string(),
        "testhost".into(),
        "v2.1.0".into(),
    );
    let (_cloud, commands) = nd_cloud::Cloud::new(config, world.nodes.clone(), Arc::new(NoQueries));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    world.wire.fails_once.store(true, SeqCst);
    let child = world.child(5);
    let thread = std::thread::spawn({
        let nodes = world.nodes.clone();
        move || nodes.run(runtime.handle(), commands)
    });
    let wanted = Sent::Create(child.machine_guid);
    wait_until("the message after the panic", || {
        assert!(!thread.is_finished(), "the thread ended");
        world.millis.fetch_add(1000, SeqCst);
        world.nodes.news.notify_one();
        world.wire.sent.lock().contains(&wanted)
    });
    world.nodes.stop();
    thread.join().unwrap();
}
