// SPDX-License-Identifier: GPL-3.0-or-later
//! What is off by default: the load for measurements, the chart of the allocator, and the charts of exporting.

use std::collections::BTreeSet;

use super::*;

#[test]
fn a_load_for_measurements_is_made_with_its_past() {
    let agent = Agent::new();
    agent.configure(
        "[plugins]\n profile = yes\n\
         [plugin:profile]\n number of threads = 2\n number of charts = 3\n number of dimensions per chart = 4\n \
         seconds to backfill = 120\n",
    );
    let running = agent.start();
    let of = |id: &str, points: &str| {
        agent.json(&format!(
            "/api/v1/data?chart=profile.chart_{id}&format=json&options=unaligned&{points}"
        ))
    };
    wait_for("the past", || {
        let answer = of("101000003", "after=-110&before=-10&points=100");
        let rows = answer["data"].as_array()?;
        let all = |row: &serde_json::Value| {
            let row = row.as_array().unwrap();
            let values = row[1..].iter().map(|value| value.as_f64());
            row.len() == 5 && values.flatten().filter(|v| v.abs() <= 16.0).count() == 4
        };
        (rows.len() >= 99 && rows.iter().all(all)).then_some(())
    });
    let charts = agent.json("/api/v1/charts");
    let made = charts["charts"].as_object().unwrap();
    let made = made.keys().filter(|id| id.starts_with("profile.")).count();
    // the others of each thread are hidden, but they are collected
    assert_eq!(made, 2);
    let conf = agent.get("/netdata.conf").1;
    assert!(conf.contains("seconds to backfill = 120"), "{conf}");
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
#[cfg(target_env = "gnu")]
fn the_allocator_has_a_chart_when_pulse_is_extended() {
    let agent = Agent::new();
    agent.configure("[pulse]\n extended = yes\n glibc mallinfo update every = 2s\n");
    let running = agent.start();
    let chart = wait_for("the chart", || {
        let chart = agent.json("/api/v1/chart?chart=netdata.glibc_mallinfo2");
        chart["dimensions"].is_object().then_some(chart)
    });
    assert_eq!(chart["update_every"], 2);
    assert_eq!(chart["dimensions"].as_object().unwrap().len(), 4);
    wait_for("used memory", || {
        let path = "/api/v1/data?chart=netdata.glibc_mallinfo2&points=1&format=json&after=-4";
        let answer = agent.json(path);
        let row = answer["data"][0].as_array()?.clone();
        (row.get(3)?.as_f64()? > 100_000.0).then_some(())
    });
    assert!(running.stop(Signal::SIGTERM).success());
}

/// The ids of the charts of exporting, once an exporter has sent for a while.
fn charts_of_exporting(pulse: &str) -> BTreeSet<String> {
    let receiver = TcpListener::bind("127.0.0.1:0").unwrap();
    let agent = Agent::new();
    agent.configure(&format!("[plugins]\n netdata pulse = {pulse}\n"));
    let conf = format!(
        "[exporting:global]\n enabled = yes\n[json:mine]\n enabled = yes\n update every = 1\n destination = {}\n",
        receiver.local_addr().unwrap()
    );
    fs::write(agent.at("etc/exporting.conf"), conf).unwrap();
    let running = agent.start();
    let (mut sent, _) = receiver.accept().unwrap();
    sent.set_read_timeout(Some(PATIENCE)).unwrap();
    // two rounds, and the charts of the first are there at the second
    let (mut text, mut buffer) = (Vec::new(), [0; 65536]);
    let lines = |text: &[u8]| {
        let times = String::from_utf8_lossy(text);
        let times = times
            .lines()
            .filter_map(|line| line.split("\"timestamp\":").nth(1));
        times
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    };
    while lines(&text) < 4 {
        let read = sent.read(&mut buffer).unwrap();
        assert!(read > 0);
        text.extend(&buffer[..read]);
    }
    let charts = agent.json("/api/v1/charts");
    let ids = charts["charts"].as_object().unwrap().keys();
    let ids = ids.filter(|id| id.starts_with("netdata.exporting_"));
    let ids = ids.cloned().collect();
    assert!(running.stop(Signal::SIGTERM).success());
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
