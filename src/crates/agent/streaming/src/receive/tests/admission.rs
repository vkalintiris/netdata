// SPDX-License-Identifier: GPL-3.0-or-later
//! Who is taken, who is refused and why, and what is set up for a child that is taken.

use std::{io::Read, time::Duration};

use nd_model::Labels;
use nd_stream_proto::handshake::HandshakeReason as Reason;
use nd_test::wait_until;

use super::super::settings::Times;
use super::RAW;
use super::parent::{self, Event, KEY, Options, Parent, RawChild, query};
use crate::send::tests::child::wall;

#[test]
fn refusals_say_why() {
    let of_key = |name: &'static str, value: &str| Options::default().with(name, value);
    let refusal = |options: Options, query: &str| {
        let parent = Parent::new(options);
        let child = RawChild::new(&parent, query);
        assert_eq!(parent.receivers.connected(), 0);
        child.reply
    };
    let denied = "You are not permitted to access this. Check the logs for more info.";
    let busy = "The server is too busy now to accept this request. Try later.";
    let ask = query(RAW);
    assert_eq!(refusal(of_key("enabled", "no"), &ask), denied);
    assert_eq!(refusal(of_key("allow from", "10.*"), &ask), denied);
    assert_eq!(refusal(of_key("allow from", "!localhost *"), &ask), denied);
    assert_eq!(refusal(Options::default(), &ask.replace(KEY, RAW)), denied);
    assert_eq!(refusal(Options::default(), &ask.replace(RAW, "x")), denied);
    assert_eq!(
        refusal(Options::default(), &ask.replace("hostname", "h")),
        denied
    );
    let mut of_machine = Options::default();
    of_machine.conf.push((RAW, "enabled", "no".into()));
    assert_eq!(refusal(of_machine, &ask), denied);
    assert_eq!(
        refusal(Options::default(), &query(parent::GUID)),
        "Don't hit me baby, you are trying to stream my localhost back"
    );

    let parent = Parent::new(of_key("allow from", "localhost"));
    let node = parent
        .hosts
        .define_virtual_node(RAW, "node", &Labels::default(), wall());
    node.unwrap();
    assert_eq!(
        RawChild::new(&parent, &ask).reply,
        "Don't hit me baby, you are trying to stream my vnode back"
    );
    let first = RawChild::accepted(&parent, "55555555-5555-5555-5555-555555555555");
    assert_eq!(
        RawChild::new(&parent, &query("55555555-5555-5555-5555-555555555555")).reply,
        "This GUID is already streaming to this server"
    );
    assert_eq!(parent.receivers.connected(), 1);
    drop(first);
    let (requests, endings) = parent.receivers.endings();
    assert_eq!(requests, 3);
    assert!(endings.contains(&(Reason::VNODE_IS_LOCAL, 1)));
    parent.receivers.shutdown();
    assert_eq!(RawChild::new(&parent, &ask).reply, busy);
}

#[test]
fn children_are_accepted_at_a_pace() {
    let parent = Parent::new(Options {
        accept_every: 1000,
        ..Options::default()
    });
    let _first = RawChild::accepted(&parent, RAW);
    let second = RawChild::new(&parent, &query("55555555-5555-5555-5555-555555555555"));
    assert!(second.reply.contains("too busy"));
}

#[test]
fn a_stale_connection_makes_room() {
    let parent = Parent::new(Options {
        times: Times {
            stale: Duration::from_secs(1),
            ..Options::default().times
        },
        ..Options::default()
    });
    let mut old = RawChild::accepted(&parent, RAW);
    // until the connection is stale: sleeping longer than this changes nothing
    std::thread::sleep(Duration::from_millis(1200));
    // another machine with a copy of its identity does not throw it out
    let other = RawChild::new(&parent, &query(RAW).replace("=raw", "=other"));
    assert!(other.reply.contains("not permitted"));
    assert!(parent.endings().is_empty());
    let new = RawChild::accepted(&parent, RAW);
    assert_eq!(parent.endings(), [Reason::STALE_RECEIVER]);
    assert_eq!(old.socket.read(&mut [0]).unwrap(), 0);
    assert_eq!(parent.receivers.connected(), 1);
    assert_eq!(
        parent
            .host(RAW)
            .unwrap()
            .connections
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    drop(new);
}

#[test]
fn health_follows_the_configuration() {
    let of = |options: Options| {
        let parent = Parent::new(options);
        let child = RawChild::accepted(&parent, RAW);
        drop(child);
        wait_until("it is gone", || !parent.endings().is_empty());
        let events = parent.events();
        let [Event::Connected(id, health), Event::Disconnected(_, end)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(id, RAW);
        (*health, end.stop_health)
    };
    let (health, stop) = of(Options::default().with("health enabled by default", "auto"));
    assert!(health.enabled && health.postponed_until > wall() && stop);
    let (health, stop) = of(Options::default().with("health enabled by default", "yes"));
    assert!(health.enabled && stop);
    let (health, stop) = of(Options::default().with("health enabled by default", "no"));
    assert_eq!(
        (health.enabled, health.postponed_until, stop),
        (false, 0, false)
    );
}
