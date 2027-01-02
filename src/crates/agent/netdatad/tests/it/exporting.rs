// SPDX-License-Identifier: GPL-3.0-or-later
//! Exporters send to other databases what is collected.

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Lines},
    net::{TcpListener, TcpStream},
};

use nd_test::in_time;

use crate::agent::{Agent, PLUGIN};

/// An agent with an exporter `mine` of this kind, and the database that it sends to.
fn with_exporter(kind: &str, options: &str) -> (Agent, TcpListener) {
    let database = TcpListener::bind("127.0.0.1:0").unwrap();
    let agent = Agent::new();
    let conf = format!(
        "[exporting:global]\n enabled = yes\n\
         [{kind}:mine]\n enabled = yes\n update every = 1s\n destination = {}\n{options}",
        database.local_addr().unwrap()
    );
    agent.write("etc/exporting.conf", &conf);
    (agent, database)
}

/// Gives `look` the lines that the exporter sends. They have no end, so there is a limit for all of it.
fn lines<T: Send + 'static>(
    database: TcpListener,
    look: impl FnOnce(Lines<BufReader<TcpStream>>) -> T + Send + 'static,
) -> T {
    in_time("what the exporter has to send", move || {
        let (stream, _) = database.accept().unwrap();
        look(BufReader::new(stream).lines())
    })
}

#[test]
fn graphite_gets_what_a_plugin_collects() {
    let (agent, database) = with_exporter("graphite", " send charts matching = test.*\n");
    agent.program("test.plugin", PLUGIN);
    let running = agent.start();
    let is_sent = lines(database, |mut lines| {
        lines.any(|line| line.unwrap().contains("test.chart.one"))
    });
    assert!(is_sent);
    let info = agent.json("/api/v1/info");
    assert_eq!(info["exporting-connectors"], "Graphite", "{info}");
    running.stop();
}

/// The ids of the charts of exporting, once an exporter has sent for a while.
fn charts_of_exporting(pulse: &str) -> BTreeSet<String> {
    let (agent, database) = with_exporter("json", "");
    agent.configure(&format!("[plugins]\n netdata pulse = {pulse}\n"));
    let running = agent.start();
    // two rounds, and the charts of the first are there at the second
    let are_there = lines(database, |mut lines| {
        let mut times = BTreeSet::new();
        lines.any(|line| {
            let line = line.unwrap();
            let time = line.split("\"timestamp\":").nth(1);
            times.extend(time.map(str::to_owned));
            times.len() == 4
        })
    });
    assert!(are_there);
    let charts = agent.json("/api/v1/charts");
    let ids = charts["charts"].as_object().unwrap().keys();
    let ids = ids.filter(|id| id.starts_with("netdata.exporting_"));
    let ids = ids.cloned().collect();
    running.stop();
    ids
}

#[test]
fn exporters_have_charts_of_their_own_only_with_pulse() {
    let ids = [
        "netdata.exporting_main_thread_cpu",
        "netdata.exporting_mine_metrics",
        "netdata.exporting_mine_bytes",
        "netdata.exporting_mine_ops",
        "netdata.exporting_mine_thread_cpu",
    ];
    assert_eq!(charts_of_exporting("yes"), ids.map(str::to_owned).into());
    assert_eq!(charts_of_exporting("no"), BTreeSet::new());
}
