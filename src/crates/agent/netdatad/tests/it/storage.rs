// SPDX-License-Identifier: GPL-3.0-or-later
//! The databases on disk, when something is wrong with them.

use std::fs;

use nd_sqlite::rusqlite::Connection;
use nd_test::{LIMIT, wait_until};
use nix::sys::signal::Signal;

use crate::agent::{Agent, PLUGIN};

/// A damaged database that is given up is not given up in silence.
#[test]
fn a_new_metadata_database_is_told_of() {
    let agent = Agent::new();
    agent.write("cache/netdata-meta.db", "not a database");
    agent.write("cache/.netdata-meta.db.delete", "");
    let running = agent.start();
    let old = agent.at("cache/netdata-meta.bad");
    let log = agent.log();
    assert!(log.contains("a new one is started"), "{log}");
    assert!(log.contains(&old.display().to_string()), "{log}");
    assert_eq!(fs::read_to_string(old).unwrap(), "not a database");
    running.stop();
}

#[test]
fn history_stays_when_only_the_contexts_cannot_be_opened() {
    let agent = Agent::new();
    let plugin = agent.program("test.plugin", PLUGIN);
    let running = agent.start();
    agent.wait_for_samples();
    running.stop();

    fs::remove_file(&plugin).unwrap();
    let file = agent.at("cache/context-meta.db");
    fs::rename(&file, agent.at("kept")).unwrap();
    fs::create_dir(&file).unwrap();
    let running = agent.start();
    agent.wait_for_samples();
    running.stop();
}

/// Without its row in the database a dimension gets another id at the next start, and what was stored of it is lost.
#[test]
fn new_charts_have_their_samples_after_a_stop_on_a_slow_disk() {
    const DIMENSIONS: i64 = 3000;
    let agent = Agent::new();
    // for the steps of the stop
    agent.configure("[logs]\n level = debug\n");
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
    let has_all = || {
        let path = "/api/v2/data?contexts=many.charts&group_by=selected&aggregation=sum&after=-300&points=1\
                    &time_group=max&options=unaligned&format=json2";
        let answer = agent.json(path);
        answer["result"]["data"][0][1][0].as_f64() == Some(DIMENSIONS as f64)
    };

    let running = agent.start();
    // while somebody else writes, nothing gets into the database: it is as slow as a disk can be
    let db = Connection::open(agent.at("cache/netdata-meta.db")).unwrap();
    db.busy_timeout(LIMIT).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    agent.write("go", "");
    wait_until("the new charts", has_all);
    running.signal(Signal::SIGTERM);
    wait_until("the end of collection", || {
        agent.log().contains("stopping step Workers")
    });
    db.execute_batch("COMMIT").unwrap();
    assert!(running.end().success());
    let stored = db.query_row(
        "SELECT count(*) FROM dimension d JOIN chart c USING (chart_id) WHERE c.context = 'many.charts'",
        [],
        |row| row.get(0),
    );
    assert_eq!(stored, Ok(DIMENSIONS));

    fs::remove_file(&plugin).unwrap();
    let running = agent.start();
    wait_until("the stored samples", has_all);
    running.stop();
}
