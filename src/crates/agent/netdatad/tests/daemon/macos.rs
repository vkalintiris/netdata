// SPDX-License-Identifier: GPL-3.0-or-later
//! What is different on macOS: the start in the background, the limit of open files, the signals.

use super::*;

/// The limit that a program gets by default is far too low for a parent.
#[test]
fn it_may_open_as_many_files_as_the_kernel_lets_a_process() {
    let agent = Agent::new();
    let line = format!(
        "ulimit -S -n 256; exec '{}' -c '{}' -D",
        env!("CARGO_BIN_EXE_netdata"),
        agent.at("etc/netdata.conf").display()
    );
    let child = agent
        .command("/bin/sh")
        .args(["-c", &line])
        .spawn()
        .unwrap();
    let running = Running {
        agent: &agent,
        child,
    };
    let (_, hard) = nd_sys::open_files_limits().unwrap();
    wait_for("the daemon to be ready", || {
        (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
    });
    // a quarter of them
    let sockets = format!("web server max sockets = {}", hard / 4);
    let (_, conf) = agent.get("/netdata.conf");
    assert!(conf.contains(&sockets), "{sockets}\n{conf}");
    let log = agent.log();
    let said = format!("allowed file descriptors: soft = 256, max = {hard}");
    assert!(log.contains(&said), "{log}");
    assert!(!log.contains("setrlimit"), "{log}");
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn signals_that_ask_for_nothing_do_not_end_it() {
    let agent = Agent::new();
    let mut running = agent.start();
    for signal in nd_sys::unix::harmless_signals() {
        running.signal(Signal::try_from(signal).unwrap());
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(running.child.try_wait().unwrap(), None);
    assert_eq!(agent.cli(&["ping"]).status.code(), Some(0));
    assert!(running.stop(Signal::SIGTERM).success());
}

/// The daemon is a second process there: who starts it has to learn how its start ended.
#[test]
fn a_start_in_the_background_tells_of_what_fails() {
    let agent = Agent::new();
    let running = agent.start();
    let second = agent.daemon().stderr(Stdio::piped()).output().unwrap();
    assert_eq!(second.status.code(), Some(1));
    let said = String::from_utf8_lossy(&second.stderr).into_owned() + &agent.log();
    assert!(said.contains("Another netdata runs"), "{said}");
    assert!(running.stop(Signal::SIGTERM).success());

    let line = format!("'{}' -c <(echo)", env!("CARGO_BIN_EXE_netdata"));
    let of_pipe = agent
        .command("/bin/bash")
        .args(["-c", &line])
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(of_pipe.status.code(), Some(1));
    let said = String::from_utf8_lossy(&of_pipe.stderr);
    assert!(said.contains("use -D"), "{said}");
}

#[test]
fn nothing_of_the_start_in_the_background_reaches_the_plugins() {
    let agent = Agent::new();
    assert!(agent.daemon().status().unwrap().success());
    wait_for("the daemon to be ready", || {
        (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
    });
    let environment = agent.text("environment");
    // it is no child of the test, so it is ended before anything is judged
    agent.cli(&["shutdown-agent"]);
    wait_for("the daemon to end", || {
        (!agent.at("run/netdata.pid").exists()).then_some(())
    });
    assert!(environment.contains("NETDATA_LIB_DIR="), "{environment}");
    assert!(environment.contains("NETDATA_RUN_DIR="), "{environment}");
    assert!(!environment.contains("NETDATA_STARTED_BY"), "{environment}");
}
