// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn a_node_whose_data_comes_late_gets_online() {
    let world = World::known(claim(1));
    let guid = Uuid::from_u128(2);
    world.hooks.empty.lock().insert(guid);
    let child = world.child(2);
    child.node_id.store(Some(Arc::new(id(2))));
    world.pass_time(60_000);
    assert_eq!(world.states(), [state(id(2), false)], "said once");
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(2000);
    assert!(world.states().contains(&state(id(2), false)));
    world.hooks.empty.lock().remove(&guid);
    world.pass_time(6000);
    assert_eq!(world.states(), [state(id(2), true)]);
    world.pass_time(60_000);
    assert_eq!(world.states(), []);
}

#[test]
fn a_child_comes_replicates_goes_and_returns() {
    let world = World::known(claim(1));
    world.hooks.replicating.lock().insert(Uuid::from_u128(2));
    let child = world.child(2);
    world.pass_time(1000);
    assert_eq!(world.states(), [Sent::Create(child.machine_guid)]);

    world.registered(child.machine_guid, id(2));
    assert_eq!(*world.daemon.told.lock(), [child.machine_guid]);
    world.pass_time(20_000);
    assert_eq!(world.take(), [], "it replicates");
    // Cloud asks, and must not wait
    world.nodes.obey(Inbound::SendNodeInstances);
    world.pass_time(1000);
    assert!(world.states().contains(&state(id(2), false)));

    world.hooks.replicating.lock().clear();
    world.pass_time(12_000);
    let sent = world.take();
    assert!(sent.contains(&state(id(2), true)), "{sent:?}");
    assert!(
        sent.iter()
            .any(|s| matches!(s, Sent::Info { child: true, version, .. }
        if version == "v2-of-child"))
    );
    world.pass_time(60_000);
    world.take();

    // it restarts, and Cloud does not hear of it
    world.leave(&child, 25_000);
    world.pass_time(10_000);
    assert_eq!(world.take(), []);
    let child = world.child(2);
    world.pass_time(500);
    assert_eq!(world.states(), [state(id(2), true)]);
    world.pass_time(60_000);
    let offline = state(id(2), false);
    assert!(!world.take().contains(&offline));

    // it goes for good
    world.leave(&child, 25_000);
    world.pass_time(24_000);
    assert!(world.states().is_empty());
    world.pass_time(2000);
    assert_eq!(world.states(), [offline]);
}

#[test]
fn labels_of_a_child_that_left_still_go_out() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    world.leave(&child, 0);
    child.change_labels(|labels| labels.set("rack", "7", LabelSource::CONFIG));
    world.pass_time(2000);
    let has_label = |sent: &Sent| matches!(sent, Sent::Info { labels, .. } if labels.contains(&("rack".into(), "7".into())));
    assert!(world.take().iter().any(has_label));
    // made ephemeral by the user, much later
    child.last_disconnected.store(1, SeqCst);
    child.set_ephemeral(true);
    world.nodes.host_changed_by_user(&child);
    world.pass_time(2000);
    let is_ephemeral = |sent: &Sent| {
        matches!(sent, Sent::Info { labels, .. }
            if labels.contains(&("_is_ephemeral".into(), "true".into())))
    };
    assert!(world.take().iter().any(is_ephemeral));
}
