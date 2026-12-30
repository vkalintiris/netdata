// SPDX-License-Identifier: GPL-3.0-or-later
//! Signals that ask for nothing, signals that arrive while the daemon starts, and the `-W` options that other programs
//! give.

use super::*;

fn send(running: &Running<'_>, signal: i32) {
    let sent = Command::new("/bin/sh")
        .args(["-c", &format!("kill -{signal} {}", running.child.id())])
        .status()
        .unwrap();
    assert!(sent.success());
}

/// A mask of `/proc/<pid>/status`, such as `SigIgn`.
fn mask(running: &Running<'_>, name: &str) -> u64 {
    let status = fs::read_to_string(format!("/proc/{}/status", running.child.id())).unwrap();
    let line = status.lines().find(|line| line.starts_with(name)).unwrap();
    u64::from_str_radix(line.split_whitespace().nth(1).unwrap(), 16).unwrap()
}

#[test]
fn signals_that_ask_for_nothing_do_not_end_it() {
    let agent = Agent::new();
    let mut running = agent.start();
    // USR1, ALRM, STKFLT, TSTP, VTALRM, PROF, IO, PWR, and real-time ones
    for signal in [10, 14, 16, 20, 26, 27, 29, 30, 34, 35, 64] {
        send(&running, signal);
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(running.child.try_wait().unwrap(), None);
    assert_eq!(agent.cli(&["ping"]).status.code(), Some(0));
    // children would inherit these two, but not a handler
    assert_eq!(mask(&running, "SigBlk"), 0);
    let ignored = mask(&running, "SigIgn");
    for signal in [10, 14, 15, 34] {
        assert_eq!(ignored & (1 << (signal - 1)), 0, "signal {signal}");
    }
    assert!(running.stop(Signal::SIGTERM).success());
}

/// The start is held where it saves its GUID, by the lock of another process that does the same.
fn signalled_while_it_starts(exit: Signal) {
    let agent = Agent::new();
    fs::create_dir(agent.at("lib/registry")).unwrap();
    let guid = agent.at("lib/registry/netdata.public.unique.id");
    let lock = fs::File::create(guid.with_extension("id.lock")).unwrap();
    lock.lock().unwrap();
    let mut running = agent.spawn();
    wait_for("the start to make a GUID", || {
        assert_eq!(running.child.try_wait().unwrap(), None);
        agent.log().contains("generating a new GUID").then_some(())
    });

    for signal in [Signal::SIGHUP, Signal::SIGUSR2, Signal::SIGUSR1, exit] {
        running.signal(signal);
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(running.child.try_wait().unwrap(), None);
    assert!(!guid.exists() && !agent.log().contains("netdata started on pid"));
    drop(lock);

    assert!(running.wait().success(), "{}", agent.log());
    assert!(agent.log().contains("netdata started on pid") && guid.exists());
    assert!(!agent.at("run/netdata.pid").exists());
    assert_eq!(agent.status()["agent"]["status"], "exited");
    assert!(agent.next_start().contains("exit instructed"));
}

#[test]
fn signals_that_arrive_during_the_start_wait_for_it() {
    for exit in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGQUIT] {
        signalled_while_it_starts(exit);
    }
}

#[test]
fn the_options_that_packages_and_tools_give_are_taken() {
    let agent = Agent::new();
    let run = |arguments: &[&str]| {
        let output = agent
            .command(env!("CARGO_BIN_EXE_netdata"))
            .arg("-c")
            .arg(agent.at("etc/netdata.conf"))
            .args(arguments)
            .stdout(Stdio::piped())
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?}");
        stdout(&output).trim().to_owned()
    };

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
    assert!(!run(&["-W", "cmakecache"]).is_empty());
}

#[test]
fn open_files_of_the_caller_are_closed_unless_it_keeps_them() {
    let agent = Agent::new();
    for (keep, open) in [("", false), ("-W keepopenfds", true)] {
        let line = format!(
            "exec 7</dev/null; exec '{}' -c '{}' {keep} -D",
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
        wait_for("the daemon to be ready", || {
            (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
        });
        let inherited = format!("/proc/{}/fd/7", running.child.id());
        let kept = fs::read_link(inherited).is_ok_and(|target| target == Path::new("/dev/null"));
        assert_eq!(kept, open);
        assert!(running.stop(Signal::SIGTERM).success());
    }
}
