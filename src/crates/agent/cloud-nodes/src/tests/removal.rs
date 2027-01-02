// SPDX-License-Identifier: GPL-3.0-or-later

use nd_metadata::Write;
use nd_model::HostError;

use super::*;

/// The child leaves, and Cloud has heard of it.
fn goes_away(world: &World, child: &Arc<Host>) {
    world.leave(child, 0);
    world.pass_time(60_000);
    world.take();
}

#[test]
fn a_removed_node_is_forgotten_there_and_here() {
    let gone = |number| Sent::State {
        id: id(number),
        live: false,
        queryable: false,
        functions: false,
    };
    let world = World::known(claim(1));
    let [one, two, three] = [2, 3, 4].map(|number| world.known_child(number));
    for child in [&one, &two, &three] {
        world.leave(child, 0);
    }
    world.pass_time(60_000);
    world.take();

    world.remove(&one);
    assert_eq!(world.take(), [gone(2)]);
    assert_eq!(
        world.daemon.writes.lock().last(),
        Some(&Write::UnregisterNode(one.machine_guid))
    );
    assert!(!world.nodes.board.lock().has(&one.machine_guid));

    // unregistered, but its data stays: Cloud asks, and does not get it back
    assert!(world.nodes.unregister(&two));
    assert!(!world.nodes.unregister(&two));
    assert_eq!(world.take(), [gone(3)]);
    world.nodes.obey(Inbound::SendNodeInstances);
    world.registered(two.machine_guid, id(3));
    world.pass_time(2000);
    assert!(two.node_id.load().is_none());
    assert!(!world.states().contains(&Sent::Create(two.machine_guid)));
    world.child(3);
    world.pass_time(1000);
    assert_eq!(world.states(), [Sent::Create(two.machine_guid)]);

    // while there is no connection
    world.disconnect();
    three.set_ephemeral(true);
    world.remove(&three);
    world.pass_time(5000);
    assert_eq!(world.take(), []);
    world.connect();
    world.pass_time(5000);
    assert!(world.take().contains(&gone(4)));
    world.pass_time(60_000);
    assert!(!world.take().contains(&gone(4)));
}

#[test]
fn a_node_cannot_be_removed_while_its_new_id_is_stored() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    child.node_id.store(None);
    goes_away(&world, &child);

    let refused = Arc::new(Mutex::new(None));
    let (hosts, host, told) = (world.hosts.clone(), child.clone(), refused.clone());
    *world.contexts.on_renamed.lock() = Some(Box::new(move || {
        *told.lock() = Some(hosts.remove_host(&host));
    }));
    world.registered(child.machine_guid, id(2));
    assert_eq!(*refused.lock(), Some(Err(HostError::Busy)));

    // afterwards it goes, and the database hears of that last
    world.remove(&child);
    assert_eq!(
        world.daemon.writes.lock().last(),
        Some(&Write::UnregisterNode(child.machine_guid))
    );
}

#[test]
fn an_id_that_comes_during_the_removal_is_dropped() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    child.node_id.store(None);
    goes_away(&world, &child);
    world.daemon.writes.lock().clear();

    let (nodes, guid) = (world.nodes.clone(), child.machine_guid);
    *world.hooks.during_removal.lock() = Some(Box::new(move || {
        nodes.obey(Inbound::CreateNodeInstanceResult(
            CreateNodeInstanceResult {
                node_id: id(2).to_string(),
                machine_guid: guid.to_string(),
            },
        ));
    }));
    world.remove(&child);
    assert_eq!(*world.daemon.writes.lock(), []);
    assert!(child.node_id.load().is_none());
}

#[test]
fn a_node_that_is_being_removed_is_not_introduced_again() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    goes_away(&world, &child);

    let (nodes, millis, host) = (world.nodes.clone(), world.millis.clone(), child.clone());
    *world.hooks.during_removal.lock() = Some(Box::new(move || {
        // something was due for it, and the thread gets to it now
        nodes.tell_state(&host, Duration::ZERO);
        millis.fetch_add(1, SeqCst);
        nodes.look();
    }));
    world.remove(&child);
    world.pass_time(60_000);
    assert!(!world.states().contains(&Sent::Create(child.machine_guid)));
    assert!(!world.nodes.board.lock().has(&child.machine_guid));
}

#[test]
fn an_ephemeral_node_tells_so_before_it_goes() {
    let world = World::known(claim(1));
    let child = world.known_child(2);
    world.leave(&child, 0);
    world.pass_time(60_000);
    child.set_ephemeral(true);
    world.take();
    world.remove(&child);
    let sent = world.take();
    assert!(matches!(
        sent[..],
        [
            Sent::Info { .. },
            Sent::State {
                queryable: false,
                ..
            }
        ]
    ));
}
