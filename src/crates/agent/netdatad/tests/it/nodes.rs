// SPDX-License-Identifier: GPL-3.0-or-later
//! Nodes that the database knows from before: the commands about them, and what the next start sees.

use nd_sqlite::rusqlite::{Connection, params};
use nd_test::{LIMIT, wait_for, wait_until};

use crate::agent::Agent;

const CHILD_A: [u8; 16] = [0xa1; 16];
const CHILD_B: [u8; 16] = [0xb2; 16];
const NODE_ID: [u8; 16] = [0xc3; 16];
const NODE_ID_TEXT: &str = "c3c3c3c3-c3c3-c3c3-c3c3-c3c3c3c3c3c3";

fn database(agent: &Agent) -> Connection {
    let db = Connection::open(agent.at("cache/netdata-meta.db")).unwrap();
    db.busy_timeout(LIMIT).unwrap();
    db
}

fn add_child(db: &Connection, id: [u8; 16], hostname: &str, last_connected: i64) {
    db.execute(
        "INSERT INTO host (host_id, hostname, registry_hostname, update_every, os, timezone, tags, hops, \
         memory_mode, abbrev_timezone, utc_offset, program_name, program_version, entries, health_enabled, \
         last_connected) VALUES (?1, ?2, ?2, 1, 'linux', 'UTC', '', 1, 5, 'UTC', 0, 'netdata', 'v0', 3600, 0, ?3)",
        params![id, hostname, last_connected],
    )
    .unwrap();
    // a host without charts is dropped when the database is opened
    db.execute(
        "INSERT INTO chart (chart_id, host_id, type, id, context, title, unit, family, chart_type, priority, \
         update_every) VALUES (?1, ?1, 'test', 'chart', 'test.chart', 't', 'u', 'f', 0, 1, 1)",
        params![id],
    )
    .unwrap();
}

fn set_node_id(db: &Connection, host: [u8; 16]) {
    db.execute(
        "UPDATE node_instance SET node_id = ?2 WHERE host_id = ?1",
        params![host, NODE_ID],
    )
    .unwrap();
}

/// Node id, last connection and `_is_ephemeral` of a stored host.
fn stored(db: &Connection, host: [u8; 16]) -> (Option<Vec<u8>>, i64, Option<String>) {
    db.query_row(
        "SELECT ni.node_id, h.last_connected, hl.label_value FROM host h \
         LEFT JOIN node_instance ni ON ni.host_id = h.host_id \
         LEFT JOIN host_label hl ON hl.host_id = h.host_id AND hl.label_key = '_is_ephemeral' \
         WHERE h.host_id = ?1",
        params![host],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .unwrap()
}

fn now() -> i64 {
    let since = std::time::UNIX_EPOCH.elapsed().unwrap();
    i64::try_from(since.as_secs()).unwrap()
}

/// What a command says, once no node is busy loading.
fn say(agent: &Agent, command: &str, argument: &str) -> String {
    wait_for("the contexts of the nodes", || {
        let text = agent.told(&format!("{command} {argument}"));
        (!text.contains("busy")).then(|| text.trim_end().to_owned())
    })
}

#[test]
fn stale_nodes_are_marked_and_removed_for_good() {
    let agent = Agent::with_history();
    let db = database(&agent);
    add_child(&db, CHILD_A, "child-a", now());
    add_child(&db, CHILD_B, "child-b", now());
    set_node_id(&db, CHILD_A);
    let node = |name: &str, id: [u8; 16]| {
        let id = uuid::Uuid::from_bytes(id);
        format!("Node '{name}' (machine guid: {id})")
    };
    let a = node("child-a", CHILD_A);
    let b = node("child-b", CHILD_B);

    let running = agent.start();
    let mark = "mark-stale-nodes-ephemeral";
    let remove = "remove-stale-node";
    assert_eq!(
        say(&agent, mark, ""),
        "Please specify a machine or node UUID or hostname"
    );
    assert_eq!(say(&agent, mark, "nobody"), "No match for \"nobody\"");
    assert!(say(&agent, remove, "tester").contains("is our localhost - not changing it"));
    assert_eq!(
        say(&agent, mark, "child-a"),
        format!("{a} has been marked ephemeral")
    );
    assert_eq!(
        say(&agent, mark, "child-a"),
        format!("{a} is already ephemeral - not changing it")
    );
    assert_eq!(
        say(&agent, mark, "ALL_NODES"),
        format!("{b} has been marked ephemeral")
    );
    assert_eq!(say(&agent, mark, "ALL_NODES"), "No stale nodes found");
    assert_eq!(
        say(&agent, remove, NODE_ID_TEXT),
        format!("{a} has been unregistered")
    );
    assert_eq!(say(&agent, remove, "child-a"), "No match for \"child-a\"");
    running.stop();

    assert_eq!(stored(&db, CHILD_A), (None, 1, Some("true".to_owned())));
    assert_eq!(stored(&db, CHILD_B).2.as_deref(), Some("true"));
    let running = agent.start();
    assert_eq!(say(&agent, remove, "child-a"), "No match for \"child-a\"");
    assert_eq!(
        say(&agent, remove, "ALL_NODES"),
        format!("{b} has been unregistered")
    );
    running.stop();
}

#[test]
fn a_node_in_memory_only_is_not_busy_for_ever() {
    let agent = Agent::new();
    agent.configure("[db]\n db = ram\n");
    agent.start().stop();
    // without dbengine the databases are still files
    add_child(&database(&agent), CHILD_A, "child-a", now());
    let running = agent.start();
    assert!(say(&agent, "remove-stale-node", "child-a").ends_with("has been unregistered"));
    running.stop();
}

#[test]
fn an_expired_node_is_unregistered() {
    let agent = Agent::with_history();
    agent.configure(
        "[db]\n cleanup orphan hosts after = 10s\n cleanup ephemeral hosts after = 10s\n",
    );
    let db = database(&agent);
    add_child(&db, CHILD_A, "child-a", now() - 1000);
    set_node_id(&db, CHILD_A);
    db.execute(
        "INSERT INTO host_label VALUES (?1, 2, '_is_ephemeral', 'true', 0)",
        params![CHILD_A],
    )
    .unwrap();
    let running = agent.start();
    wait_until("the node to be unregistered", || {
        let (node_id, last_connected, _) = stored(&db, CHILD_A);
        node_id.is_none() && last_connected == 1
    });
    running.stop();
    let running = agent.start();
    assert!(agent.log().contains("Skipping unregistered ephemeral host"));
    running.stop();
}

#[test]
fn the_local_host_has_its_node_id_again() {
    let agent = Agent::with_history();
    database(&agent)
        .execute(
            "UPDATE node_instance SET node_id = ?1 WHERE host_id IN (SELECT host_id FROM host WHERE hops = 0)",
            params![NODE_ID],
        )
        .unwrap();
    let running = agent.start();
    let (_, body) = agent.get("/api/v2/nodes");
    assert!(body.contains(NODE_ID_TEXT), "{body}");
    running.stop();
}
