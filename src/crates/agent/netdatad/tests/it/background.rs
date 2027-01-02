// SPDX-License-Identifier: GPL-3.0-or-later
//! The start in the background, as service scripts and users at a prompt do it.

use std::{io::Read, process::Command, sync::mpsc};

use nd_test::{LIMIT, wait_until};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};

use crate::agent::Agent;

/// A daemon that is no child of the test, so this ends it also when the test fails.
struct Background<'a>(&'a Agent);

impl<'a> Background<'a> {
    fn start(agent: &'a Agent, command: &mut Command) -> Self {
        let background = Self(agent);
        assert!(command.status().unwrap().success());
        wait_until("the daemon to be ready", || agent.is_ready());
        background
    }
}

impl Drop for Background<'_> {
    fn drop(&mut self) {
        // without a pid file it has ended
        let Ok(pid) = self.0.text("run/netdata.pid").trim().parse() else {
            return;
        };
        let pid = Pid::from_raw(pid);
        let _ = kill(pid, Signal::SIGKILL);
        // not `wait_until`: the test may be failing already
        let begun = std::time::Instant::now();
        while kill(pid, None).is_ok() && begun.elapsed() < LIMIT {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[test]
fn it_goes_to_the_background() {
    let agent = Agent::new();
    let _running = Background::start(&agent, &mut agent.daemon());
    let pid = agent.text("run/netdata.pid").trim().parse().unwrap();
    let pid = Pid::from_raw(pid);
    kill(pid, Signal::SIGTERM).unwrap();
    wait_until("the daemon to end", || kill(pid, None).is_err());
    assert_eq!(agent.status()["agent"]["status"], "exited");
}

/// A script that reads the output of `netdata` must not wait for as long as the daemon runs.
#[test]
fn it_lets_go_of_the_output_of_its_caller() {
    let agent = Agent::new();
    let (mut output, both) = std::io::pipe().unwrap();
    let mut command = agent.daemon();
    command.stdout(both.try_clone().unwrap()).stderr(both);
    let _running = Background::start(&agent, &mut command);
    // it holds the other end of the pipe
    drop(command);
    let (tell, ended) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = output.read_to_end(&mut Vec::new());
        let _ = tell.send(());
    });
    let ended = ended.recv_timeout(LIMIT);
    assert!(ended.is_ok(), "the daemon holds the output of its caller");
}

/// The daemon is a second process there: who starts it has to learn how its start ended.
#[cfg(target_os = "macos")]
#[test]
fn a_start_in_the_background_tells_of_what_fails() {
    use std::process::Stdio;

    let agent = Agent::new();
    let running = agent.start();
    let second = agent.daemon().stderr(Stdio::piped()).output().unwrap();
    assert_eq!(second.status.code(), Some(1));
    let said = String::from_utf8_lossy(&second.stderr).into_owned() + &agent.log();
    assert!(said.contains("Another netdata runs"), "{said}");
    running.stop();

    // what the first process read is not there for the second
    let netdata = crate::agent::netdata();
    let netdata = netdata.display();
    for line in [
        format!("'{netdata}' -c <(echo)"),
        format!("echo | '{netdata}' -c /dev/stdin"),
    ] {
        let of_pipe = agent
            .command("/bin/bash")
            .args(["-c", &line])
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&of_pipe.stderr);
        assert_eq!(of_pipe.status.code(), Some(1), "{line}: {said}");
        assert!(said.contains("use -D"), "{line}: {said}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn nothing_of_the_start_in_the_background_reaches_the_plugins() {
    let agent = Agent::new();
    let _running = Background::start(&agent, &mut agent.daemon());
    let environment = agent.text("environment");
    assert!(environment.contains("NETDATA_LIB_DIR="), "{environment}");
    assert!(environment.contains("NETDATA_RUN_DIR="), "{environment}");
    assert!(!environment.contains("NETDATA_STARTED_BY"), "{environment}");
}
