// SPDX-License-Identifier: GPL-3.0-or-later
//! Exporters send to other databases what is collected.

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader},
    net::TcpListener,
};

use nd_test::LIMIT;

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

/// The lines that the exporter sends, without an end.
fn lines(database: &TcpListener) -> impl Iterator<Item = String> + use<> {
    let (stream, _) = database.accept().unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    BufReader::new(stream).lines().map(Result::unwrap)
}

#[test]
fn graphite_gets_what_a_plugin_collects() {
    let (agent, database) = with_exporter("graphite", " send charts matching = test.*\n");
    agent.program("test.plugin", PLUGIN);
    let running = agent.start();
    let sent = lines(&database).find(|line| line.contains("test.chart.one"));
    assert!(sent.is_some());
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
    let mut times = BTreeSet::new();
    for line in lines(&database) {
        let time = line.split("\"timestamp\":").nth(1);
        times.extend(time.map(str::to_owned));
        if times.len() == 4 {
            break;
        }
    }
    assert_eq!(times.len(), 4);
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
