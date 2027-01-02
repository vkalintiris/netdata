// SPDX-License-Identifier: GPL-3.0-or-later
//! Virtual nodes of a plugin: their points, labels and staleness as the C daemon had them, and which node cannot be taken.

use std::sync::Arc;

use nd_ingest::Stop;
use nd_model::Host;

use crate::daemon::{CHILD, Daemon, LOCAL, dimension_points, feed, replay};

const A: &str = "55555555-5555-5555-5555-555555555555";
const B: &str = "66666666-6666-6666-6666-666666666666";

fn host(daemon: &Daemon, guid: &str) -> Arc<Host> {
    let guid = nd_model::machine_guid(guid).unwrap();
    daemon.hosts.by_guid(&guid).unwrap()
}

#[test]
fn virtual_nodes_as_in_c() {
    let log = include_str!("../fixtures/plugin-vnodes.lines");
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/plugin-vnodes.json")).unwrap();
    let start: u64 = log.split_once(' ').unwrap().0.parse().unwrap();

    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let mut done = 0;
    // the times at which the C daemon was asked about its nodes
    for (moment, after) in [("early", 3), ("stale", 14), ("back", 29)] {
        let until = log
            .split_inclusive('\n')
            .take_while(|line| {
                let time: u64 = line.split_once(' ').unwrap().0.parse().unwrap();
                time <= start + after * 1_000_000
            })
            .map(str::len)
            .sum();
        replay(&daemon, &mut session, &log[done..until]);
        done = until;
        for (name, guid) in [("vnode-a", A), ("vnode-b", B)] {
            let wanted = expected["states"][moment][name].as_str().unwrap();
            let is_virtual = host(&daemon, guid).is_virtual();
            assert_eq!(is_virtual, wanted == "reachable", "{moment}: {name}");
        }
    }

    for (key, guid) in [(A, A), (B, B), ("local", LOCAL)] {
        let labels = host(&daemon, guid).labels().clone();
        let have: serde_json::Map<_, _> = labels
            .iter()
            .map(|l| (l.name.as_str().to_owned(), l.value.as_str().into()))
            .collect();
        assert_eq!(
            serde_json::Value::from(have),
            expected["labels"][key],
            "{key}"
        );
    }
    for guid in [A, B] {
        let chart = host(&daemon, guid).chart_by_id("v.one").unwrap();
        let have = dimension_points(&chart.dimension("x").unwrap());
        let wanted = expected["points"][guid].as_array().unwrap();
        assert_eq!(have.len(), wanted.len(), "{guid}: {have:?}");
        for (have, wanted) in have.iter().zip(wanted) {
            assert_eq!(have.0, wanted[0].as_i64().unwrap(), "{guid}");
            assert!(
                (have.1 - wanted[1].as_f64().unwrap()).abs() < 1e-2,
                "{guid}: {have:?}"
            );
        }
    }

    session.close();
    assert!(!host(&daemon, A).is_virtual() && !host(&daemon, B).is_virtual());
}

/// A virtual node of Windows says which one in `_os_name`; the name of its system stays that of the family, as in C.
#[test]
fn the_name_of_a_virtual_nodes_system_follows_its_labels() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let mut send = |lines: String| {
        for line in lines.split_inclusive('\n') {
            session.feed(line.as_bytes(), &mut Vec::new()).unwrap();
        }
    };
    let name = || {
        let info = host(&daemon, A).info().clone();
        info.system
            .get(nd_system_info::SystemField::HostOsName)
            .map(str::to_owned)
    };

    send(format!(
        "HOST_DEFINE {A} 'n'\nHOST_LABEL _os 'windows'\nHOST_LABEL _os_name 'Server 2022'\nHOST_DEFINE_END\n"
    ));
    assert_eq!(name().as_deref(), Some("Microsoft Windows"));

    for (os, said, wanted) in [
        ("linux", "Debian", "Debian"),
        ("windows", "Server 2025", "Microsoft Windows"),
    ] {
        send(format!(
            "HOST {A}\nLABEL _os 1 '{os}'\nLABEL _os_name 1 '{said}'\nOVERWRITE labels\n"
        ));
        assert_eq!(name().as_deref(), Some(wanted));
    }
}

#[test]
fn a_virtual_node_with_our_guid_is_this_host() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let other = "55555555-5555-5555-5555-555555555555";
    let lines = format!(
        "HOST_DEFINE {LOCAL} me\nHOST_LABEL site x\nHOST_DEFINE_END\n\
         CHART t.defined '' T u f ctx line 1 1\nDIMENSION a\nBEGIN t.defined\nSET a = 1\nEND\n\
         HOST_DEFINE {other} other\nHOST_DEFINE_END\nCHART t.theirs '' T u f ctx line 1 1\n\
         HOST {LOCAL}\nCHART t.selected '' T u f ctx line 1 1\n"
    );
    assert_eq!(feed(&mut session, &lines), Ok(String::new()));
    let local = &daemon.localhost;
    for id in ["t.defined", "t.selected"] {
        assert!(local.chart_by_id(id).is_some(), "{id}");
    }
    assert!(local.chart_by_id("t.theirs").is_none());
    assert_eq!(&*local.info().hostname, "local");
    assert!(local.labels().get("site").is_none());
    assert!(!local.is_virtual());
}

/// The child may go later, so the node is not given up.
#[test]
fn a_virtual_node_that_a_child_still_has_is_tried_again() {
    let daemon = Daemon::new();
    let _child = daemon.child_host();
    let mut session = daemon.plugin();
    let lines = format!("HOST_DEFINE {CHILD} node\nHOST_DEFINE_END\n");
    assert_eq!(feed(&mut session, &lines), Err(Stop::Retry));
}
