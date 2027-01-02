// SPDX-License-Identifier: GPL-3.0-or-later
//! A measurement.

use uuid::Uuid;

use crate::{
    Child, Rounds,
    tests::{
        daemon::{chart, directory},
        harness::{Setup, Stage},
    },
};

fn resident_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
    line.and_then(|line| line.split_whitespace().next()?.parse().ok())
        .unwrap_or_default()
}

/// Prints how long a round takes with 1,000 hosts of 100 alerts each. Half of them have a lookup. `NETDATA_TEST_HOSTS` sets
/// another number. Run it as `cargo test --release -p nd-health -- --ignored --nocapture a_round_over_many_hosts`.
#[test]
#[ignore = "a measurement: it takes long, and more than 1 GiB"]
fn a_round_over_many_hosts() {
    let hosts_wanted =
        std::env::var("NETDATA_TEST_HOSTS").map_or(1000, |count| count.parse().unwrap());
    const CHARTS: usize = 10;
    let rules: String = (0..10)
        .map(|rule| {
            let value = if rule % 2 == 0 { "calc: $value" } else { "lookup: average -10s of value" };
            format!("template: rule{rule}\non: test.load\nevery: 10s\n{value}\nwarn: $this > 1{rule}\n\n")
        })
        .collect();
    let directory = directory(&rules);
    let stage = Stage::new(Setup {
        history: 60,
        ..Setup::new(directory.path())
    });
    let health = &stage.health;
    let empty = resident_kib();
    let on = Child {
        is_on: true,
        delay: 0,
        log_retention: 86_400,
    };
    let hosts: Vec<_> = (0..hosts_wanted)
        .map(|number| {
            let guid = Uuid::from_u128(number as u128 + 1).to_string();
            let spec = crate::tests::harness::host_spec(&guid, "child", 60);
            let host = stage.hosts.define_host(&spec, health.clock()).unwrap();
            host.attach(health.clock()).unwrap();
            health.child_connected(&host, &on);
            for number in 0..CHARTS {
                stage.chart(&host, &chart(&format!("test.chart{number}")));
            }
            host
        })
        .collect();
    let with_charts = resident_kib();
    let collect = |value| {
        stage.clock.pass(1);
        for host in &hosts {
            for chart in host.charts() {
                stage.collect(&chart, &[("value", value)]);
            }
        }
    };
    for _ in 0..12 {
        collect(1);
    }
    let mut rounds = Rounds::default();
    let mut round = |what: &str| {
        let start = std::time::Instant::now();
        health.round(&mut rounds);
        println!("{what}: {:?}", start.elapsed());
    };
    round("alerts are made, and evaluated for the first time");
    collect(1);
    round("nothing is due");
    for turn in 0..3 {
        for _ in 0..10 {
            collect(1);
        }
        round(&format!("all are evaluated, turn {turn}"));
    }
    for _ in 0..10 {
        collect(1);
    }
    let alerts: usize = hosts
        .iter()
        .map(|host| health.alerts_of_host(host).len())
        .sum();
    assert_eq!(alerts, hosts_wanted * 100);
    println!(
        "{alerts} alerts; KiB for charts {}, then for alerts {}; memory() {:?}",
        with_charts - empty,
        resident_kib() - with_charts,
        health.memory()
    );
    for _ in 0..10 {
        collect(100);
    }
    round("all are raised, with their messages");
}
