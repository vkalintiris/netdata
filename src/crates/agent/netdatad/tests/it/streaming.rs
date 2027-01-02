// SPDX-License-Identifier: GPL-3.0-or-later
//! Children stream to a parent, over the socket of its web server.

use std::io::{Read, Write};

use nd_test::{LIMIT, wait_for};

use crate::{
    agent::{Agent, PLUGIN},
    alerts::TEST_HIGH,
};

const KEY: &str = "11111111-2222-3333-4444-555555555555";

/// What an agent knows of a node.
fn instance(agent: &Agent, name: &str) -> Option<serde_json::Value> {
    let info = agent.json("/api/v3/node_instances");
    let nodes = info["nodes"].as_array()?;
    let node = nodes.iter().find(|node| node["nm"] == name)?;
    Some(node["instances"][0].clone())
}

pub fn parent(options: &str) -> Agent {
    let parent = Agent::new();
    parent.configure("[global]\n hostname = parent\n[health]\n run at least every = 1s\n");
    let accept = format!("[{KEY}]\n enabled = yes\n{options}");
    parent.write("etc/stream.conf", &accept);
    parent
}

pub fn child(name: &str, parent: &Agent) -> Agent {
    let child = Agent::new();
    child.configure(&format!(
        "[global]\n hostname = {name}\n[health]\n enabled = no\n"
    ));
    child.program("test.plugin", PLUGIN);
    let send = format!(
        "[stream]\n enabled = yes\n api key = {KEY}\n reconnect delay = 5\n destination = unix:{}\n",
        parent.at("run/web.sock").display()
    );
    child.write("etc/stream.conf", &send);
    child
}

#[test]
fn a_parent_has_the_history_the_functions_and_the_alerts_of_a_child() {
    let parent = parent(" db = alloc\n postpone alerts on connect = 0\n");
    parent.write("etc/health.d/test.conf", TEST_HIGH);
    let child = child("child", &parent);

    // the child is first, so the parent has to ask for what it missed
    let sending = child.start();
    let before = wait_for("samples", || {
        Some(child.samples()).filter(|samples| samples.len() > 3)
    });
    let receiving = parent.start();
    let known = wait_for("the history", || {
        let known = parent.samples_of("child");
        // a request names the time before its first sample, and there is none before the first of all: C has it so too
        let is_complete = before.keys().skip(1).all(|time| known.contains_key(time));
        is_complete.then_some(known)
    });
    assert!(known.values().all(|v| *v == 42.5), "{known:?}");

    let raised = wait_for("the alert of the child", || {
        let alarms = parent.json("/host/child/api/v1/alarms");
        let alarm = alarms["alarms"]["test.chart.test_high"].clone();
        (alarm["status"] == "WARNING").then_some(alarm)
    });
    assert_eq!(raised["value"], 42.5);

    let answer = wait_for("the function of the child", || {
        let answer = parent.json("/host/child/api/v1/function?function=test-function&timeout=10");
        (answer["status"] != 404).then_some(answer)
    });
    assert_eq!(answer["from"], "child", "{answer}");

    let shown = wait_for("the child to be online", || {
        instance(&parent, "child").filter(|shown| shown["ingest"]["status"] == "online")
    });
    assert_eq!(shown["ingest"]["type"], "child", "{shown}");
    let shown = instance(&child, "child").unwrap();
    let path = &shown["stream"]["destination"]["streaming_path"];
    let path = path.as_array().unwrap_or_else(|| panic!("{shown}"));
    let names: Vec<_> = path.iter().map(|agent| &agent["hostname"]).collect();
    assert_eq!(names, ["child", "parent"], "{shown}");

    // it stays for queries when it is gone
    sending.stop();
    wait_for("the end of the child", || {
        let shown = instance(&parent, "child")?;
        (shown["ingest"]["status"] == "offline").then_some(())
    });
    assert!(parent.samples_of("child").len() >= known.len());
    // the end of its plugin is not the end of its charts
    let charts = parent.json("/host/child/api/v1/charts");
    assert!(charts["charts"]["test.chart"].is_object(), "{charts}");
    wait_for("the end of its alert", || {
        let alarms = parent.json("/host/child/api/v1/alarms?all");
        let alarms = alarms["alarms"].as_object()?;
        alarms.is_empty().then_some(())
    });
    receiving.stop();
}

/// The next start of the parent judges by the stored time of the last connection which ephemeral nodes are expired.
#[test]
fn an_ephemeral_child_that_came_back_as_it_was_is_not_expired() {
    let parent = parent("");
    parent.configure("[db]\n cleanup ephemeral hosts after = 1h\n");
    let child = child("child", &parent);
    child.configure("[global]\n is ephemeral node = yes\n");

    let receiving = parent.start();
    let db = nd_sqlite::rusqlite::Connection::open(parent.at("cache/netdata-meta.db")).unwrap();
    db.busy_timeout(LIMIT).unwrap();
    let last_connected = |least: i64| {
        wait_for("the time of the connection", || {
            let sql = "SELECT last_connected FROM host WHERE hostname = 'child'";
            let stored = db.query_row(sql, [], |row| row.get::<_, i64>(0)).ok()?;
            (stored >= least).then_some(stored)
        })
    };
    let sending = child.start();
    let first = last_connected(1);
    wait_for("samples", || {
        (parent.samples_of("child").len() > 3).then_some(())
    });
    sending.stop();
    let sending = child.start();
    last_connected(first + 1);
    sending.stop();
    receiving.stop();

    let receiving = parent.start();
    wait_for("the history of the child", || {
        (parent.samples_of("child").len() > 3).then_some(())
    });
    receiving.stop();

    db.execute(
        "UPDATE host SET last_connected = last_connected - 5000 WHERE hostname = 'child'",
        [],
    )
    .unwrap();
    let receiving = parent.start();
    assert!(instance(&parent, "child").is_none());
    receiving.stop();
}

/// The children have what the parent lost, and send it again.
#[test]
fn a_parent_that_was_killed_gets_everything_again() {
    let parent = parent("");
    let names = ["one", "two"];
    let children = names.map(|name| child(name, &parent));
    let receiving = parent.start();
    let sending = children.each_ref().map(Agent::start);
    let enough = |name: &str, least: usize| {
        wait_for("the samples of a child", || {
            Some(parent.samples_of(name)).filter(|samples| samples.len() >= least)
        })
    };
    for name in names {
        enough(name, 5);
    }
    receiving.kill();
    let at_the_end = children.each_ref().map(Agent::samples);

    let receiving = parent.start();
    for ((name, child), before) in names.iter().zip(&children).zip(&at_the_end) {
        // it has caught up when it has newer samples than those of the time without a parent
        let newest = *before.keys().max().unwrap();
        let after = wait_for("the child to come back", || {
            let after = parent.samples_of(name);
            after.keys().any(|time| *time > newest).then_some(after)
        });
        let first = *after.keys().min().unwrap();
        let missing: Vec<_> = child
            .samples()
            .into_keys()
            .filter(|time| *time >= first && *time <= newest && !after.contains_key(time))
            .collect();
        assert!(missing.len() <= 1, "{name}: {missing:?} of {after:?}");
        assert!(after.len() >= 5, "{name}: {after:?}");
    }
    for sending in sending {
        sending.stop();
    }
    receiving.stop();
}

/// The socket takes connections long before the daemon can answer. Whoever is told `busy` stays away for up to two minutes.
#[test]
fn a_child_that_comes_during_the_start_is_taken() {
    let parent = parent("");
    let receiving = parent.spawn(&mut parent.in_foreground());
    let mut line = wait_for("the socket", || {
        std::os::unix::net::UnixStream::connect(parent.at("run/web.sock")).ok()
    });
    line.set_read_timeout(Some(LIMIT)).unwrap();
    write!(
        line,
        "STREAM key={KEY}&hostname=early&machine_guid=33333333-2222-3333-4444-555555555555&update_every=1&ver=1 \
         HTTP/1.1\r\nUser-Agent: test/1\r\nAccept: */*\r\n\r\n"
    )
    .unwrap();
    let mut reply = [0; 11];
    line.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"Hit me baby");
    drop(line);
    receiving.stop();
}
