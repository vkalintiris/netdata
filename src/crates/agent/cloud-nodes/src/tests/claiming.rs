// SPDX-License-Identifier: GPL-3.0-or-later

use nd_metadata::Write;

use super::*;

#[test]
fn what_happens_while_the_daemon_starts_is_told_later() {
    let world = World::starting(Some(claim(1)));
    world.local.node_id.store(Some(Arc::new(id(1))));
    let child = world.child(2);
    child.node_id.store(Some(Arc::new(id(2))));
    assert_eq!(world.nodes.local_node_id(), Some(id(1)));
    assert_eq!(world.nodes.contexts_state(), nd_contexts::Cloud::Offline);
    assert!(world.nodes.update_node_info().contains("not connected"));

    world.join();
    world.connect();
    world.pass_time(1000);
    assert_eq!(world.states(), [state(id(2), true)]);
}

#[test]
fn the_first_claim_introduces_this_agent() {
    let world = World::new(Some(claim(1)), false);
    assert_eq!(
        *world.daemon.writes.lock(),
        [
            Write::InvalidateNodeIds {
                host: LOCAL,
                claim_id: Some(claim(1))
            },
            Write::ClaimId {
                host: LOCAL,
                claim_id: Some(claim(1))
            }
        ]
    );
    let labels = world.local.labels().clone();
    let value = |name| labels.get(name).map(|value| value.to_string());
    assert_eq!(value("_aclk_available").as_deref(), Some("true"));
    assert_eq!(value("_aclk_proxy").as_deref(), Some("none"));
    assert_eq!(value("_mqtt_version").as_deref(), Some("5"));
    assert_eq!(
        value("_aclk_ng_new_cloud_protocol").as_deref(),
        Some("true")
    );

    world.connect();
    world.pass_time(5000);
    assert_eq!(world.take(), [], "Cloud may ask first");

    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    assert_eq!(world.take(), [Sent::Create(LOCAL)]);
    world.pass_time(8000);
    assert_eq!(world.take(), [], "nothing is told of a node without an id");

    world.registered(LOCAL, id(1));
    let stored = Write::NodeId {
        host: LOCAL,
        node_id: Some(id(1)),
    };
    assert_eq!(world.daemon.writes.lock().last(), Some(&stored));
    assert_eq!(world.nodes.local_node_id(), Some(id(1)));
    world.pass_time(5000);
    let sent = world.take();
    let online = Sent::State {
        id: id(1),
        live: true,
        queryable: true,
        functions: true,
    };
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent.contains(&online));
    let Some(Sent::Info { child, version, .. }) =
        sent.iter().find(|s| matches!(s, Sent::Info { .. }))
    else {
        panic!("no info in {sent:?}");
    };
    assert_eq!((*child, version.as_str()), (false, "v2-of-parent"));

    world.pass_time(40_000);
    assert_eq!(
        world.take(),
        [
            online,
            Sent::Manifest(id(1), vec![]),
            Sent::Collectors(id(1), vec![])
        ]
    );
    // Cloud repeats itself: the id is not stored again
    let writes = world.daemon.writes.lock().len();
    world.registered(LOCAL, id(1));
    assert_eq!(world.daemon.writes.lock().len(), writes);
    assert_eq!(*world.daemon.told.lock(), Vec::<Uuid>::new());
}

#[test]
fn nodes_are_introduced_although_cloud_never_asks() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    world.claim(claim(2));
    world.connect();
    world.pass_time(9000);
    assert_eq!(world.take(), []);
    world.pass_time(3000);
    let sent = world.take();
    assert_eq!(sent.len(), 2, "{sent:?}");
    for guid in [LOCAL, child.machine_guid] {
        assert!(sent.contains(&Sent::Create(guid)));
    }
}

#[test]
fn an_id_that_does_not_come_is_asked_for_again_ever_more_slowly() {
    let world = World::new(Some(claim(1)), false);
    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    let mut times = Vec::new();
    for second in 0..1000 {
        for sent in world.take() {
            assert_eq!(sent, Sent::Create(LOCAL));
            times.push(second);
        }
        world.pass_time(1000);
    }
    let pauses: Vec<_> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert_eq!(pauses.len(), 5, "{times:?}");
    for (pause, wanted) in pauses.iter().zip([10, 60, 120, 240, 480]) {
        assert!((wanted..wanted + 3).contains(pause), "{pauses:?}");
    }
    assert_eq!(crate::pass::pause_after(u32::MAX).as_secs(), 3600);

    // a new connection begins again
    world.disconnect();
    world.connect();
    world.pass_time(12_000);
    assert!(!world.take().is_empty());
    world.registered(LOCAL, id(1));
    world.pass_time(7_200_000);
    assert!(!world.take().contains(&Sent::Create(LOCAL)));
}

#[test]
fn a_restart_keeps_the_node_ids() {
    let world = World::new(Some(claim(1)), true);
    world.local.node_id.store(Some(Arc::new(id(1))));
    // loaded once more
    world.nodes.claim_id_changed(Some(claim(1)));
    assert_eq!(*world.daemon.writes.lock(), []);
    let archived = world
        .hosts
        .define_archived_host(
            &spec(&Uuid::from_u128(7).to_string(), "old"),
            nd_model::Labels::default(),
            900,
            900,
        )
        .unwrap();
    archived.node_id.store(Some(Arc::new(id(7))));

    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    let mut states = world.states();
    states.sort_by_key(|sent| format!("{sent:?}"));
    assert_eq!(states.len(), 2);
    assert!(states.contains(&state(id(7), false)));
    world.pass_time(60_000);
    let about_archived =
        |sent: &Sent| matches!(sent, Sent::Info { id: node, .. } if *node == id(7));
    assert!(!world.take().iter().any(about_archived));
}

#[test]
fn a_new_claim_introduces_all_nodes_again() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    let other = world.child(3);
    world.pass_time(1000);
    assert!(world.states().contains(&Sent::Create(other.machine_guid)));
    world.daemon.told.lock().clear();

    world.claim(claim(2));
    let writes = world.daemon.writes.lock().clone();
    let claimed = Some(claim(2));
    assert_eq!(
        writes[writes.len() - 2..],
        [
            Write::InvalidateNodeIds {
                host: LOCAL,
                claim_id: claimed
            },
            Write::ClaimId {
                host: LOCAL,
                claim_id: claimed
            }
        ]
    );
    assert_eq!(world.nodes.local_node_id(), None);
    let told: HashSet<_> = world.daemon.told.lock().iter().copied().collect();
    assert_eq!(told, [child.machine_guid, other.machine_guid].into());

    // the answer to a question of the claim before
    world.registered(other.machine_guid, id(3));
    assert!(other.node_id.load().is_none());

    world.connect();
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    let introduced: HashSet<_> = world
        .states()
        .into_iter()
        .map(|sent| match sent {
            Sent::Create(guid) => guid,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        introduced,
        [LOCAL, child.machine_guid, other.machine_guid].into()
    );
    world.registered(child.machine_guid, id(22));
    world.pass_time(5000);
    let sent = world.take();
    assert!(sent.contains(&state(id(22), true)), "{sent:?}");
    assert!(
        sent.iter()
            .any(|s| matches!(s, Sent::Info { id: node, .. } if *node == id(22)))
    );
}

#[test]
fn what_cloud_gets_wrong_changes_nothing() {
    let world = World::known(claim(1));
    let writes = world.daemon.writes.lock().len();
    for (machine_guid, node_id) in [
        ("", ""),
        ("garbage", "garbage"),
        (&*LOCAL.to_string(), "00000000-0000-0000-0000-000000000000"),
        (&*Uuid::from_u128(99).to_string(), &*id(9).to_string()),
    ] {
        world.nodes.obey(Inbound::CreateNodeInstanceResult(
            CreateNodeInstanceResult {
                node_id: node_id.into(),
                machine_guid: machine_guid.into(),
            },
        ));
    }
    assert_eq!(world.daemon.writes.lock().len(), writes);
    assert_eq!(world.nodes.local_node_id(), Some(id(1)));

    world.check(claim(2), id(1), 5);
    world.check(claim(1), id(9), 5);
    world.pass_time(2000);
    assert_eq!(*world.contexts.checks.lock(), []);
}

#[test]
fn a_claim_changes_the_label_of_the_proxy() {
    let world = World::new(Some(claim(1)), false);
    let label = || {
        let labels = world.local.labels();
        labels.get("_aclk_proxy").map(|value| value.to_string())
    };
    assert_eq!(label().as_deref(), Some("none"));
    world.wire.has_proxy.store(true, SeqCst);
    // the same claim, loaded again
    world.nodes.claim_id_changed(Some(claim(1)));
    assert_eq!(label().as_deref(), Some("HTTP"));
}
