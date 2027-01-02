// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands of `netdatacli`. Those about nodes, alerts and Cloud are tested with these.

use std::fs;

use nd_cli::Answer;
use nd_test::wait_until;
use nix::sys::signal::Signal;

use crate::agent::Agent;

#[test]
fn a_running_daemon_answers() {
    let agent = Agent::new();
    let running = agent.start();
    let version =
        option_env!("NETDATA_BUILD_VERSION").unwrap_or(concat!("v", env!("CARGO_PKG_VERSION")));
    assert_eq!(agent.told("version"), format!("netdata {version}"));
    assert_eq!(agent.json("/api/v1/info")["version"], version);
    assert!(agent.told("dyncfg-tree").contains("\"version\""));
    assert_eq!(agent.told("read-config netdata|global|hostname"), "tester");
    // collectors add their settings when they first run, so the text can grow between the two
    wait_until("the same settings both ways", || {
        let (_, conf) = agent.get("/netdata.conf");
        agent.told("dumpconfig").trim_end() == conf.trim_end()
    });
    let wrong = agent.ask("nonsense");
    assert_eq!((wrong.code, wrong.informative), (1, false), "{wrong:?}");
    assert!(wrong.text.is_some_and(|text| !text.is_empty()));
    running.stop();
}

/// As `logrotate` needs it.
#[test]
fn a_log_that_was_moved_away_is_opened_again() {
    let agent = Agent::new();
    let running = agent.start();
    let log = agent.at("log/daemon.log");
    fs::rename(&log, agent.at("log/daemon.log.1")).unwrap();
    assert_eq!(agent.ask("reopen-logs"), Answer::silent());
    assert!(log.exists());
    running.signal(Signal::SIGHUP);
    wait_until("SIGHUP", || agent.log().contains("SIGHUP"));
    running.stop();
}

#[test]
fn without_a_daemon_the_client_says_so() {
    let answer = Agent::new().ask("ping");
    assert_eq!((answer.code, answer.informative), (255, false));
    let said = answer.text.unwrap();
    assert!(
        said.contains("Make sure the netdata service is running."),
        "{said}"
    );
}
