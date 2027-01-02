// SPDX-License-Identifier: GPL-3.0-or-later
//! What `netdata` does without running as the daemon: the `-W` options that packages and other tools give.

use std::process::Stdio;

use nd_sqlite::rusqlite::Connection;
use serde_json::Value;

use crate::agent::{Agent, NO_CLOUD};

/// Runs `netdata` with these options. What it prints.
fn run(agent: &Agent, options: &[&str]) -> String {
    let mut command = agent.daemon();
    command.args(options).stdout(Stdio::piped());
    let output = command.output().unwrap();
    assert!(output.status.success(), "{options:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn settings_are_read_and_written() {
    let agent = Agent::new();
    let run = |options: &[&str]| run(&agent, options);
    let get = |file: &str, key: &str| run(&["-W", "get2", file, "global", key, "unset"]);
    assert_eq!(get("netdata", "hostname"), "tester");
    assert_eq!(get("cloud", "url"), NO_CLOUD);
    let both = [
        "-W", "set2", "cloud", "global", "rooms", "there", "-W", "get2", "cloud", "global",
        "rooms", "unset",
    ];
    assert_eq!(run(&both), "there");
    let other = [
        "-W", "set2", "netdata", "global", "mine", "yes", "-W", "get", "global", "mine", "no",
    ];
    assert_eq!(run(&other), "yes");
}

#[test]
fn installed_plugins_are_in_the_build_information() {
    let agent = Agent::new();
    for name in ["apps.plugin", "cgroup-network"] {
        agent.write(&format!("plugins/{name}"), "");
    }
    let json: Value = serde_json::from_str(&run(&agent, &["-W", "buildinfojson"])).unwrap();
    let plugins = &json["plugins"];
    assert_eq!(plugins["apps"], true);
    assert_eq!(plugins["cgroup-network"], true);
    assert_eq!(plugins["perf"], false);
    assert!(!run(&agent, &["-W", "cmakecache"]).is_empty());
}

#[test]
fn alerts_of_charts_that_are_gone_are_cleaned_up() {
    let agent = Agent::with_history();
    let db = Connection::open(agent.at("cache/netdata-meta.db")).unwrap();
    db.execute(
        "INSERT INTO health_log (host_id, alarm_id, name, chart) \
         SELECT host_id, 1, 'gone', 'no.chart' FROM host WHERE hops = 0",
        [],
    )
    .unwrap();
    let mut options = vec!["-W", "sqlite-alert-cleanup"];
    // where the user of the daemon is missing, it ran as root
    if nix::unistd::geteuid().is_root() {
        options.splice(..0, ["-u", "root"]);
    }
    run(&agent, &options);
    let count: i64 = db
        .query_row("SELECT count(*) FROM health_log", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}
