// SPDX-License-Identifier: GPL-3.0-or-later
//! Nodes that the database knows from before: the commands about them, and what the next start sees. And what else the
//! daemon tells about itself.

use nd_sqlite::rusqlite::{Connection, params};

use super::*;

const CHILD_A: [u8; 16] = [0xa1; 16];
const CHILD_B: [u8; 16] = [0xb2; 16];
const NODE_ID: [u8; 16] = [0xc3; 16];
const NODE_ID_TEXT: &str = "c3c3c3c3-c3c3-c3c3-c3c3-c3c3c3c3c3c3";

fn database(agent: &Agent) -> Connection {
    let db = Connection::open(agent.at("cache/netdata-meta.db")).unwrap();
    db.busy_timeout(PATIENCE).unwrap();
    db
}

/// An agent that ran once, so that it has its databases.
fn used_agent() -> Agent {
    let agent = Agent::new();
    let running = agent.start();
    // a host without charts is dropped when the database is opened, and the first ones come with the next second
    wait_for("a chart", || {
        let charts = agent.json("/api/v1/charts");
        (charts["charts_count"].as_u64()? > 0).then_some(())
    });
    assert!(running.stop(Signal::SIGTERM).success());
    agent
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
        let output = agent.cli(&[command, argument]);
        assert_eq!(output.status.code(), Some(0));
        let text = stdout(&output).trim_end().to_owned();
        (!text.contains("busy")).then_some(text)
    })
}

fn configure(agent: &Agent, more: &str) {
    let path = agent.at("etc/netdata.conf");
    let conf = fs::read_to_string(&path).unwrap();
    fs::write(&path, format!("{conf}{more}")).unwrap();
}

#[test]
fn stale_nodes_are_marked_and_removed_for_good() {
    let agent = used_agent();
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
    assert!(running.stop(Signal::SIGTERM).success());

    assert_eq!(stored(&db, CHILD_A), (None, 1, Some("true".to_owned())));
    assert_eq!(stored(&db, CHILD_B).2.as_deref(), Some("true"));
    let running = agent.start();
    assert_eq!(say(&agent, remove, "child-a"), "No match for \"child-a\"");
    assert_eq!(
        say(&agent, remove, "ALL_NODES"),
        format!("{b} has been unregistered")
    );
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn a_node_in_memory_only_is_not_busy_for_ever() {
    let agent = Agent::new();
    configure(&agent, "[db]\n db = ram\n");
    assert!(agent.start().stop(Signal::SIGTERM).success());
    // without dbengine the databases are still files
    add_child(&database(&agent), CHILD_A, "child-a", now());
    let running = agent.start();
    assert!(say(&agent, "remove-stale-node", "child-a").ends_with("has been unregistered"));
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn an_expired_node_is_unregistered() {
    let agent = used_agent();
    configure(
        &agent,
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
    wait_for("the node to be unregistered", || {
        let (node_id, last_connected, _) = stored(&db, CHILD_A);
        (node_id.is_none() && last_connected == 1).then_some(())
    });
    assert!(running.stop(Signal::SIGTERM).success());
    let running = agent.start();
    assert!(agent.log().contains("Skipping unregistered ephemeral host"));
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn the_local_host_has_its_node_id_again() {
    let agent = used_agent();
    database(&agent)
        .execute(
            "UPDATE node_instance SET node_id = ?1 WHERE host_id IN (SELECT host_id FROM host WHERE hops = 0)",
            params![NODE_ID],
        )
        .unwrap();
    let running = agent.start();
    let (_, body) = agent.get("/api/v2/nodes");
    assert!(body.contains(NODE_ID_TEXT), "{body}");
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn installed_plugins_are_in_the_build_information() {
    let agent = Agent::new();
    for name in ["apps.plugin", "cgroup-network"] {
        fs::write(agent.at("plugins").join(name), "").unwrap();
    }
    let output = agent
        .daemon()
        .args(["-W", "buildinfojson"])
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let plugins = &json["plugins"];
    assert_eq!(plugins["apps"], true);
    assert_eq!(plugins["cgroup-network"], true);
    assert_eq!(plugins["perf"], false);
}

/// The SIGTERM of a machine that goes down, with `systemctl` saying so.
#[cfg(target_os = "linux")]
#[test]
fn the_exit_line_and_the_status_tell_a_system_shutdown() {
    let agent = Agent::new();
    let bin = agent.at("bin");
    fs::create_dir(&bin).unwrap();
    let fake = bin.join("systemctl");
    fs::write(&fake, "#!/bin/sh\necho stopping\nexit 1\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = agent
        .daemon()
        .arg("-D")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .spawn()
        .unwrap();
    wait_for("the daemon to be ready", || {
        assert!(child.try_wait().unwrap().is_none(), "{}", agent.log());
        (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
    });
    let running = Running {
        agent: &agent,
        child,
    };
    assert!(running.stop(Signal::SIGTERM).success());
    assert!(
        agent.reasons().contains("system-shutdown"),
        "{}",
        agent.reasons()
    );
    let log = agent.log();
    let line = log
        .lines()
        .find(|line| line.contains("NETDATA SHUTDOWN: initializing"))
        .unwrap();
    assert!(line.contains("02f47d350af5449197bf7a95b605a468"), "{line}");
    assert!(line.contains("level=notice"), "{line}");
}

#[test]
fn alerts_of_charts_that_are_gone_are_cleaned_up() {
    let agent = used_agent();
    let db = database(&agent);
    db.execute(
        "INSERT INTO health_log (host_id, alarm_id, name, chart) \
         SELECT host_id, 1, 'gone', 'no.chart' FROM host WHERE hops = 0",
        [],
    )
    .unwrap();
    let mut cleanup = agent.daemon();
    // where the user of the daemon is missing, it ran as root
    if nix::unistd::geteuid().is_root() {
        cleanup.args(["-u", "root"]);
    }
    let status = cleanup
        .args(["-W", "sqlite-alert-cleanup"])
        .status()
        .unwrap();
    assert!(status.success());
    let count: i64 = db
        .query_row("SELECT count(*) FROM health_log", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

/// Without its row in the database a dimension gets another id at the next start, and what was stored of it is lost.
#[test]
fn new_charts_have_their_samples_after_a_stop_on_a_slow_disk() {
    const DIMENSIONS: i64 = 3000;
    let agent = Agent::new();
    let go = agent.at("go");
    let plugin = agent.program(
        "test.plugin",
        &format!(
            "while [ ! -e '{}' ]; do sleep 0.1; done\n\
             awk 'BEGIN {{ for (c = 0; c < 300; c++) {{ \
               printf \"CHART many.c%d \\x27\\x27 title things family many.charts line 100 1\\n\", c; \
               for (d = 0; d < 10; d++) printf \"DIMENSION d%d\\n\", d }} }}'\n\
             while :; do awk 'BEGIN {{ for (c = 0; c < 300; c++) {{ printf \"BEGIN many.c%d\\n\", c; \
               for (d = 0; d < 10; d++) printf \"SET d%d = 1\\n\", d; print \"END\" }} }}'; sleep 1; done",
            go.display()
        ),
    );
    // each dimension has the value 1
    let count = || {
        let path = "/api/v2/data?contexts=many.charts&group_by=selected&aggregation=sum&after=-300&points=1\
                    &time_group=max&options=unaligned&format=json2";
        let answer = agent.json(path);
        answer["result"]["data"][0][1][0].as_f64()
    };

    let running = agent.start();
    // while somebody else writes, nothing gets into the database: it is as slow as a disk can be
    let db = database(&agent);
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    fs::write(&go, "").unwrap();
    wait_for("the new charts", || {
        count().filter(|&n| n == DIMENSIONS as f64)
    });
    running.signal(Signal::SIGTERM);
    std::thread::sleep(Duration::from_millis(1500));
    db.execute_batch("COMMIT").unwrap();
    assert!(running.wait().success());
    let stored = db.query_row(
        "SELECT count(*) FROM dimension d JOIN chart c USING (chart_id) WHERE c.context = 'many.charts'",
        [],
        |row| row.get(0),
    );
    assert_eq!(stored, Ok(DIMENSIONS));

    fs::remove_file(&plugin).unwrap();
    let running = agent.start();
    wait_for("the stored samples", || {
        count().filter(|&n| n == DIMENSIONS as f64)
    });
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn history_stays_when_only_the_contexts_cannot_be_opened() {
    let agent = Agent::new();
    let plugin = agent.program(
        "test.plugin",
        "echo \"CHART test.chart '' 'A title' things family test.context line 100 1\"\n\
         echo 'DIMENSION one'\n\
         while echo BEGIN test.chart && echo SET one = 7 && echo END; do sleep 1; done",
    );
    let running = agent.start();
    wait_for("samples", || Some(samples(&agent)).filter(|s| s.len() > 2));
    assert!(running.stop(Signal::SIGTERM).success());

    fs::remove_file(&plugin).unwrap();
    let file = agent.at("cache/context-meta.db");
    fs::rename(&file, agent.at("kept")).unwrap();
    fs::create_dir(&file).unwrap();
    let running = agent.start();
    wait_for("the stored samples", || {
        Some(samples(&agent)).filter(|s| s.len() > 2)
    });
    assert!(running.stop(Signal::SIGTERM).success());
}
