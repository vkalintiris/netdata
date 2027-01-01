// SPDX-License-Identifier: GPL-3.0-or-later
//! Signals that ask for nothing, signals that arrive while the daemon starts, and the `-W` options that other programs
//! give.

use super::*;

#[cfg(target_os = "linux")]
fn send(running: &Running<'_>, signal: i32) {
    let sent = Command::new("/bin/sh")
        .args(["-c", &format!("kill -{signal} {}", running.child.id())])
        .status()
        .unwrap();
    assert!(sent.success());
}

/// A mask of `/proc/<pid>/status`, such as `SigIgn`.
#[cfg(target_os = "linux")]
fn mask(running: &Running<'_>, name: &str) -> u64 {
    let status = fs::read_to_string(format!("/proc/{}/status", running.child.id())).unwrap();
    let line = status.lines().find(|line| line.starts_with(name)).unwrap();
    u64::from_str_radix(line.split_whitespace().nth(1).unwrap(), 16).unwrap()
}

// it asks by numbers of Linux
#[cfg(target_os = "linux")]
#[test]
fn signals_that_ask_for_nothing_do_not_end_it() {
    let agent = Agent::new();
    let mut running = agent.start();
    // the C library keeps those below it for itself: musl has one more of them
    let first_real_time = libc::SIGRTMIN();
    // USR1, ALRM, STKFLT, TSTP, VTALRM, PROF, IO, PWR, and real-time ones
    for signal in [10, 14, 16, 20, 26, 27, 29, 30, first_real_time, 36, 64] {
        send(&running, signal);
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(running.child.try_wait().unwrap(), None);
    assert_eq!(agent.cli(&["ping"]).status.code(), Some(0));
    // children would inherit these two, but not a handler
    assert_eq!(mask(&running, "SigBlk"), 0);
    let ignored = mask(&running, "SigIgn");
    for signal in [10, 14, 15, first_real_time] {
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

/// Whether a process has `file` open under a number.
fn has_open(pid: u32, number: i32, file: &str) -> bool {
    if cfg!(target_os = "linux") {
        let link = fs::read_link(format!("/proc/{pid}/fd/{number}"));
        return link.is_ok_and(|target| target == Path::new(file));
    }
    if cfg!(target_os = "macos") {
        let mut list = Command::new("/usr/sbin/lsof");
        // it ends with 1 when there is none
        let output = list
            .args([
                "-a",
                "-p",
                &pid.to_string(),
                "-d",
                &number.to_string(),
                "-F",
                "n",
            ])
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(!text.is_empty() || output.status.code() == Some(1));
        return text
            .lines()
            .any(|line| line.strip_prefix('n') == Some(file));
    }
    let mut list = Command::new("procstat");
    let output = list
        .args(["-h", "files", &pid.to_string()])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    text.lines().any(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        words.get(2) == Some(&number.to_string().as_str()) && words.last() == Some(&file)
    })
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
        let kept = has_open(running.child.id(), 7, "/dev/null");
        assert_eq!(kept, open);
        assert!(running.stop(Signal::SIGTERM).success());
    }
}

/// Without room for its threads the daemon ends, and says why. FreeBSD counts of a stack only what was used.
#[cfg(target_os = "linux")]
#[test]
fn a_daemon_that_cannot_start_its_threads_ends() {
    let agent = Agent::new();
    // eight workers with 1 GiB of stack each do not fit into 4 GiB
    agent.configure("[global]\n cpu cores = 8\n pthread stack size = 1GiB\n");
    let line = format!(
        "ulimit -v 4194304 && exec '{}' -c '{}' -D",
        env!("CARGO_BIN_EXE_netdata"),
        agent.at("etc/netdata.conf").display()
    );
    let child = agent
        .command("/bin/sh")
        .args(["-c", &line])
        .spawn()
        .unwrap();
    let mut running = Running {
        agent: &agent,
        child,
    };
    let ended = wait_for("the daemon to end", || running.child.try_wait().unwrap());
    assert_eq!(ended.code(), Some(1), "{}", agent.log());
    assert!(
        agent
            .log()
            .contains("Cannot start the threads of the daemon"),
        "{}",
        agent.log()
    );
}

/// A damaged database that is given up is not given up in silence.
#[test]
fn a_new_metadata_database_is_told_of() {
    let agent = Agent::new();
    fs::write(agent.at("cache/netdata-meta.db"), "not a database").unwrap();
    fs::write(agent.at("cache/.netdata-meta.db.delete"), "").unwrap();
    let running = agent.start();
    let old = agent.at("cache/netdata-meta.bad");
    let log = agent.log();
    assert!(log.contains("a new one is started"), "{log}");
    assert!(log.contains(&old.display().to_string()), "{log}");
    assert_eq!(fs::read_to_string(old).unwrap(), "not a database");
    assert!(running.stop(Signal::SIGTERM).success());
}

/// A script that reads the output of `netdata` must not wait for as long as the daemon runs.
#[test]
fn a_daemon_in_the_background_lets_go_of_the_output_of_its_caller() {
    let agent = Agent::new();
    let (mut output, both) = std::io::pipe().unwrap();
    let mut caller = agent
        .daemon()
        .stdout(both.try_clone().unwrap())
        .stderr(both)
        .spawn()
        .unwrap();
    let (tell, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = output.read_to_end(&mut Vec::new());
        let _ = tell.send(());
    });
    assert!(caller.wait().unwrap().success());
    wait_for("the daemon to be ready", || {
        (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
    });
    let ended = ended.recv_timeout(Duration::from_secs(5));
    // it is no child of the test, so it is ended before anything is judged
    agent.cli(&["shutdown-agent"]);
    wait_for("the daemon to end", || {
        (!agent.at("run/netdata.pid").exists()).then_some(())
    });
    assert!(ended.is_ok(), "the daemon holds the output of its caller");
}
