// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon as somebody runs it at a prompt of Windows.

use std::{
    net::TcpListener,
    process::{Command, Stdio},
};

use nd_cli::Answer;

use crate::agent::{Agent, netdata};

#[test]
fn it_answers_over_http_and_its_pipe() {
    let agent = Agent::new();
    let running = agent.start();
    assert!(agent.get("/api/v1/info").0.starts_with("HTTP/1.1 200"));
    for (command, expected) in [
        ("reopen-logs", 0),
        ("reload-health", 0),
        ("read-config cloud|global|url", 0),
        ("aclk-state json", 0),
        ("no-such-command", 1),
    ] {
        let answer = agent.ask(command);
        assert_eq!(answer.code, expected, "{command}: {answer:?}");
    }
    let pid = agent.text("run/netdata.pid");
    assert_eq!(pid.trim(), running.pid().to_string());

    assert_eq!(agent.ask("shutdown-agent"), Answer::leaving());
    assert_eq!(running.end().code(), Some(0));
    assert!(!agent.at("run/netdata.pid").exists());
    assert_eq!(agent.status()["agent"]["status"], "exited");
}

/// It would write into the files of the first.
#[test]
fn a_second_daemon_does_not_start() {
    let agent = Agent::new();
    let running = agent.start();
    let second = agent.spawn(&mut agent.in_foreground());
    assert_eq!(second.end().code(), Some(1));
    assert!(agent.is_ready());
    running.stop();
}

#[test]
fn it_comes_back_after_it_was_killed() {
    let agent = Agent::new();
    agent.start().kill();
    let guid = agent.guid();
    let running = agent.start();
    assert!(agent.get("/api/v1/info").1.contains(&guid));
    running.stop();
}

#[test]
fn a_port_that_is_taken_fails_the_start() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let agent = Agent::new();
    let address = taken.local_addr().unwrap();
    agent.configure(&format!("[web]\n bind to = {address}\n"));
    let failing = agent.spawn(&mut agent.in_foreground());
    assert_eq!(failing.end().code(), Some(1));
}

#[test]
fn what_it_prints_gets_into_a_pipe() {
    for (arguments, text) in [
        (&["-v"][..], "netdata v"),
        (&["-h"], "-W"),
        (&["-W", "buildinfo"], "Version"),
    ] {
        let mut command = Command::new(netdata());
        let command = command.args(arguments).stdin(Stdio::null());
        let printed = command.output().unwrap();
        assert!(printed.status.success(), "{arguments:?}");
        let printed = String::from_utf8_lossy(&printed.stdout);
        assert!(printed.contains(text), "{arguments:?}: {printed}");
    }
}
