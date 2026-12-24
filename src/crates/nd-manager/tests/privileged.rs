// SPDX-License-Identifier: GPL-3.0-or-later

//! End-to-end checks of the launcher. They need root, so `run-privileged.sh` runs them in a container; a plain
//! `cargo test` says so and runs none.
//!
//! The one binary plays every part: the test driver, the Agent, and the programs the Agent starts.

// The manager reaps every child of its process, also those the driver starts.
#![allow(clippy::zombie_processes)]

use nd_manager::client::{Channel, Process};
use nd_manager::launcher::{Config, Launcher};
use nd_manager::policy::Policy;
use nd_manager::proto::{CHANNEL_ENV, PROGRAMS_ENV, Request, Status};
use nd_manager::service::Service;
use nd_manager::setup::{account, prepare_process};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{PermissionsExt, chown, symlink};
use std::os::unix::process::CommandExt;
use std::time::{Duration, Instant};

#[path = "privileged/hostile.rs"]
mod hostile;
#[path = "privileged/own_user.rs"]
mod own_user;
#[path = "privileged/paths.rs"]
mod paths;
#[path = "privileged/programs.rs"]
mod programs;
#[path = "privileged/settings.rs"]
mod settings;
#[path = "privileged/state.rs"]
mod state;
#[path = "privileged/stopping.rs"]
mod stopping;

const UID: u32 = 7001;
const GID: u32 = 7002;
const EXTRA_GROUP: u32 = 7003;
const OTHER_UID: u32 = 7100;
/// The name of UID.
const ACCOUNT: &str = "tester";

/// Where run-privileged.sh installs this binary, and the names the policy knows it by.
const HOME: &str = "/opt/t";
const NAMES: [&str; 18] = [
    "agent",
    "probe",
    "rooted",
    "plain",
    "nested",
    "helper",
    "roomy",
    "needy",
    "pair",
    "patient",
    "extra",
    "private",
    "hostile",
    "inspector",
    "fallback",
    "service",
    "owner",
    "modest",
];
/// What an administrator could give to the service, and what a service manager adds.
const SERVICE_ENV: [(&str, &str); 6] = [
    ("DB_PASSWORD", "administrator"),
    ("PATH", "/service"),
    ("LD_BIND_NOW", "1"),
    ("GLIBC_TUNABLES", "glibc.malloc.arena_max=1"),
    ("NOTIFY_SOCKET", "/run/systemd/notify"),
    ("WATCHDOG_USEC", "1"),
];
const GRACE: Duration = Duration::from_millis(500);
/// Longer than any mode of the driver takes. A manager that hangs fails the run instead of blocking it.
const TIME_LIMIT: u32 = 30;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("agent") => agent(args.get(2).map(String::as_str)),
        Some("driver") => driver(&args[2]),
        Some(part) => programs::play(part, &args),
        None => println!("privileged: not run, needs root; use nd-manager/tests/run-privileged.sh"),
    }
}

fn driver(mode: &str) {
    unsafe { libc::alarm(TIME_LIMIT) };
    if mode == "killed" {
        return killed_manager();
    }
    if mode == "own-user-manager" {
        return own_user::manager();
    }
    if mode == "able-user" {
        return own_user::able_user();
    }
    let me = format!("{HOME}/privileged");
    install(&me);
    match mode {
        "state" => return state::directories(),
        "files" => return state::files(),
        "settings" => return settings::settings(),
        "paths" => return paths::paths(),
        "own-user" => return own_user::driver(),
        _ => {}
    }
    let mut other_user = std::process::Command::new(&me)
        .arg("sleep")
        .uid(OTHER_UID)
        .gid(OTHER_UID)
        .stdin(std::process::Stdio::null())
        .stdout(File::open("/etc/passwd").unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // What a careless parent could hand to the manager.
    unsafe {
        libc::signal(libc::SIGPROF, libc::SIG_IGN);
        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
        libc::dup2(0, 20);
        libc::umask(0);
        let mut files: libc::rlimit = std::mem::zeroed();
        libc::getrlimit(libc::RLIMIT_NOFILE, &mut files);
        files.rlim_cur = 100;
        libc::setrlimit(libc::RLIMIT_NOFILE, &files);
    }
    prepare_process().unwrap();
    let error = account("gid-of-root").err().expect("an error");
    assert!(error.contains("privileges of root"), "{error}");

    let config = Config {
        policy: Policy::from_json(&policy()).unwrap(),
        release: "/".into(),
        netdata: account(ACCOUNT).unwrap().0,
        own_user: None,
        env: BTreeMap::from([
            ("PATH".into(), "/usr/sbin:/usr/bin:/sbin:/bin".into()),
            ("NETDATA_FIXED".into(), "manager".into()),
            ("NETDATA_TEST".into(), "manager".into()),
        ]),
        service_env: BTreeMap::from(SERVICE_ENV.map(|(n, v)| (n.into(), v.into()))),
        directory: HOME.into(),
        stop_grace: GRACE,
    };
    if mode == "powerless" {
        let cap_kill: libc::c_ulong = 5;
        unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap_kill, 0, 0, 0) };
        let error = Launcher::new(config).err().expect("an error");
        assert!(error.ends_with(": kill"), "{error}");
        println!("ok   a manager that could not stop programs does not start");
        return;
    }
    let began = Instant::now();
    if mode == "stops" {
        // The first three must do nothing: only SIGTERM stops the manager.
        let signals = [libc::SIGHUP, libc::SIGUSR1, libc::SIGUSR2, libc::SIGTERM];
        std::process::Command::new(&me)
            .args(["signal", &std::process::id().to_string()])
            .args(signals.map(|signal| signal.to_string()))
            .spawn()
            .unwrap();
    }
    let mut launcher = Launcher::new(config).unwrap();
    let own = |fd: BorrowedFd| fd.try_clone_to_owned().unwrap();
    let stdio = || {
        [
            own(std::io::stdin().as_fd()),
            own(std::io::stdout().as_fd()),
            own(std::io::stderr().as_fd()),
        ]
    };
    let error = launcher.start(&request("missing", &[]), stdio());
    assert!(error.is_err_and(|e| e.contains("No such file")));
    if mode == "slow" || mode == "traced" {
        stopping::driver(mode, launcher, stdio());
        return other_user.kill().unwrap();
    }
    let root = launcher
        .start(&request("agent", &["agent", mode]), stdio())
        .unwrap();
    let status = launcher.run(root, &mut Service::default());
    assert!(
        other_user.try_wait().unwrap().is_none(),
        "the launcher touched a process it did not start"
    );
    other_user.kill().unwrap();
    match mode {
        "checks" | "old-kernel" => std::process::exit((status.unwrap() != 0) as i32),
        // The Agent died while its plugins ran: none may survive it.
        "dies" => {
            assert_eq!(status.unwrap(), 7 << 8);
            assert_nothing_left();
            println!("ok   nothing outlives the Agent");
        }
        "stops" => {
            assert!(began.elapsed() >= Duration::from_secs(2), "stopped early");
            assert_eq!(status.unwrap(), libc::SIGTERM);
            assert_nothing_left();
            println!("ok   stopping the manager stops everything");
        }
        _ => panic!("{mode}"),
    }
}

/// The names of the policy are links to this binary, so one file can have an entry for each purpose.
fn install(me: &str) {
    for name in NAMES {
        let _ = symlink(me, format!("{HOME}/{name}"));
    }
    let setuid = format!("{HOME}/setuid");
    // An orphan of an earlier mode may still run it.
    let _ = fs::remove_file(&setuid);
    fs::copy(me, &setuid).unwrap();
    fs::set_permissions(&setuid, fs::Permissions::from_mode(0o4755)).unwrap();
    let file_caps = format!("{HOME}/filecaps");
    fs::copy(me, &file_caps).unwrap();
    hostile::set_net_raw(&file_caps);
    // What tegrastats must be for ndsudo to run it: a program, not a link.
    fs::copy(me, "/usr/bin/tegrastats").unwrap();
    for dir in ["/opt/writable", "/opt/links"] {
        fs::create_dir_all(dir).unwrap();
        chown(dir, Some(UID), Some(GID)).unwrap();
    }
    fs::copy(me, "/opt/writable/program").unwrap();
    let _ = symlink(me, "/opt/links/linked");
    fs::create_dir_all("/opt/granted").unwrap();
    let _ = symlink(me, "/opt/granted/granted");
    hostile::grant("/opt/granted");
    // A link to a directory, then a relative one, then an absolute one, all of root's.
    let _ = symlink("t", "/opt/chain");
    let _ = symlink("../t/agent", format!("{HOME}/rootlink"));
    let mut passwd = File::options().append(true).open("/etc/passwd").unwrap();
    writeln!(passwd, "other:x:{OTHER_UID}:{OTHER_UID}::/:/bin/sh").unwrap();
    writeln!(passwd, "{ACCOUNT}:x:{UID}:{GID}::/:/bin/sh").unwrap();
    writeln!(passwd, "gid-of-root:x:{UID}:0::/:/bin/sh").unwrap();
    let mut group = File::options().append(true).open("/etc/group").unwrap();
    writeln!(group, "extra:x:{EXTRA_GROUP}:{ACCOUNT}").unwrap();
}

fn policy() -> String {
    let entry = |name: &str, more: &str| {
        let home = &HOME[1..];
        format!(r#""{name}": {{"path":"{home}/{name}","max_args":9,{more}}}"#)
    };
    let entries = [
        entry(
            "agent",
            r#""user":"netdata","no_new_privs":false,"max_running":1,"service_env":true,
            "may_start":["probe","rooted","plain","nested","roomy","needy","pair","patient","extra","private",
                "hostile","inspector","fallback","service","owner","modest","linked","granted","rootlink","program","missing","apps.plugin","ndsudo"]"#,
        ),
        r#""probe": {"path":"opt/t/probe","user":"netdata","max_args":2,"caller_env":["NETDATA_TEST"],
            "capabilities":["dac_read_search","sys_ptrace"]}"#
            .into(),
        entry("rooted", r#""user":"root","capabilities":["sys_rawio"]"#),
        entry("plain", r#""user":"netdata""#),
        entry(
            "nested",
            r#""user":"netdata","may_start":["helper"],"max_children":2"#,
        ),
        entry("helper", r#""user":"netdata","capabilities":["net_raw"]"#),
        // The container has no sys_module.
        entry(
            "roomy",
            r#""user":"netdata","capabilities":["dac_read_search"],
            "optional_capabilities":["sys_ptrace","sys_module"]"#,
        ),
        entry("needy", r#""user":"netdata","capabilities":["sys_module"]"#),
        entry("pair", r#""user":"netdata","max_running":2"#),
        entry("patient", r#""user":"netdata","stop_seconds":1"#),
        entry("extra", r#""user":"netdata","extra_fds":2"#),
        entry("private", r#""user":"netdata","capabilities":["dac_read_search"]"#),
        entry("hostile", r#""user":"netdata","may_start":["plain"]"#),
        entry(
            "inspector",
            r#""user":"root","capabilities":["dac_read_search","sys_ptrace"]"#,
        ),
        entry(
            "fallback",
            r#""user":"netdata","first_of":[["sys_module"],["net_raw"],["dac_read_search"]]"#,
        ),
        entry("service", r#""user":"netdata","service_env":true"#),
        entry("owner", r#""user":"setuid","capabilities":["dac_read_search"]"#),
        entry(
            "modest",
            r#""user":"netdata","optional_capabilities":["net_raw"]"#,
        ),
        r#""linked": {"path":"opt/links/linked","user":"netdata","max_args":2}"#.into(),
        r#""granted": {"path":"opt/granted/granted","user":"netdata","max_args":2}"#.into(),
        r#""rootlink": {"path":"opt/chain/rootlink","user":"netdata","max_args":2}"#.into(),
        r#""program": {"path":"opt/writable/program","user":"root"}"#.into(),
        r#""missing": {"path":"opt/missing","user":"root"}"#.into(),
        // Of a component that is not installed.
        r#""absent": {"path":"opt/absent","user":"netdata","capabilities":["sys_module"]}"#.into(),
        entry(
            "apps.plugin",
            r#""user":"netdata","capabilities":["dac_read_search","sys_ptrace"]"#,
        ),
        entry(
            "ndsudo",
            r#""user":"setuid","capabilities":["setuid","setgid"],"extra_fds":2"#,
        ),
    ];
    format!(r#"{{"programs":{{{}}}}}"#, entries.join(","))
}

/// Nothing can stop the programs of a manager that was killed but the kernel.
fn killed_manager() {
    let mut manager = std::process::Command::new(format!("{HOME}/privileged"))
        .args(["driver", "waits"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(read_line(manager.stdout.as_mut().unwrap()), "ready");
    assert!(processes_of_netdata() >= 2);
    manager.kill().unwrap();
    assert_nothing_left();
    println!("ok   nothing outlives a killed manager");
}

/// A process that was killed takes a moment to go.
fn assert_nothing_left() {
    assert_nothing_left_of(UID, 0);
}

/// But for as many processes as there were `before`.
fn assert_nothing_left_of(uid: u32, before: usize) {
    let began = Instant::now();
    while processes_of(uid) > before {
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "programs are left"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn processes_of_netdata() -> usize {
    processes_of(UID)
}

fn processes_of(uid: u32) -> usize {
    let entries = fs::read_dir("/proc").unwrap().flatten();
    let processes = entries.filter(|e| e.file_name().to_str().unwrap().parse::<u32>().is_ok());
    processes
        .filter_map(|e| fs::read_to_string(e.path().join("status")).ok())
        .filter(|s| s.contains("\nUid:") && field(s, "Uid").starts_with(&uid.to_string()))
        .filter(|s| !field(s, "State").starts_with('Z'))
        .count()
}

fn agent(mode: Option<&str>) {
    let channel = unsafe { Channel::from_env() }.unwrap().expect("a channel");
    match mode {
        Some("dies") => {
            let (_process, mut out) = start(&channel, "plain", &["stubborn"]);
            read_line(&mut out);
            let (_process, mut out) = start(&channel, "private", &["escape"]);
            read_line(&mut out);
            std::process::exit(7);
        }
        Some("stops") => {
            let (_process, mut out) = start(&channel, "plain", &["stubborn"]);
            read_line(&mut out);
            std::thread::sleep(Duration::from_secs(600));
        }
        Some("waits") => {
            let _process = start(&channel, "plain", &["sleep"]);
            println!("ready");
            std::thread::sleep(Duration::from_secs(600));
        }
        Some("own-user") => own_user::agent(&channel),
        Some("slow") => stopping::slow_agent(),
        Some("traced") => stopping::agent_with_traced_program(&channel),
        Some("old-kernel") => {
            return run_checks(
                &channel,
                &[
                    (
                        "without ambient capabilities, root has its own",
                        limited_root,
                    ),
                    ("so do setuid entries", setuid_entry),
                    ("others run without, or not at all", no_ambient_capabilities),
                    ("the Agent itself has no privileges", agent_is_plain),
                ],
            );
        }
        _ => {}
    }
    let checks: &[Check] = &[
        ("exact capabilities as netdata", exact_capabilities),
        ("root limited to its capabilities", limited_root),
        (
            "missing optional capabilities are dropped",
            optional_capabilities,
        ),
        (
            "a missing capability has a substitute",
            substitute_capabilities,
        ),
        (
            "setuid entries are root for their caller, within limits",
            setuid_entry,
        ),
        (
            "only setuid entries carry the securebits marker",
            securebits_marker,
        ),
        (
            "missing required capabilities refuse the start",
            required_capabilities,
        ),
        ("the Agent itself has no privileges", agent_is_plain),
        (
            "setuid files work only where the policy allows",
            setuid_files,
        ),
        (
            "capabilities reach children unless given up",
            inherited_capabilities,
        ),
        ("stdio connects caller and program", stdio),
        ("extra descriptors start at 3", extra_descriptors),
        ("exit status is reported", exit_status),
        ("only standard descriptors are inherited", descriptors),
        ("sessions and signals start clean", clean_process),
        ("files are private and many can be open", file_limits),
        ("environment comes from the manager", environment),
        (
            "the environment of the service reaches those it is for",
            service_environment,
        ),
        ("programs start in the configured directory", directory),
        ("callers learn what they may start", program_names),
        ("requests outside the policy are refused", refusals),
        ("malformed requests are harmless", malformed),
        ("refused requests leak no descriptors", refused_descriptors),
        ("each program has a limit", program_limit),
        ("each caller has a limit", caller_limit),
        ("stopping kills the whole group", stopping),
        ("programs get their own time to stop", own_grace),
        ("helpers start through the plugin's own channel", helpers),
        (
            "a status nobody reads does not block",
            hostile::unread_status,
        ),
        ("a caller blocks only itself", hostile::blocked_channel),
        (
            "a program that the manager traces is killed",
            hostile::tracing_manager,
        ),
        (
            "a program frozen before exec blocks nobody",
            hostile::frozen_start,
        ),
        (
            "a path others can change is refused",
            hostile::links_of_others,
        ),
        (
            "privileged orphans die with their program",
            hostile::escaped_child,
        ),
        (
            "orphans of setuid entries die with their program",
            hostile::escaped_child_of_setuid_entry,
        ),
        (
            "orphans that got privileges from files are left alone",
            hostile::escaped_children_of_files,
        ),
        (
            "the real apps.plugin reads other users' processes",
            apps_plugin,
        ),
        ("the real ndsudo runs as root without setuid", ndsudo),
        ("the real ndsudo supervises over fds 3 and 4", tegrastats),
    ];
    run_checks(&channel, checks);
}

type Check = (&'static str, fn(&Channel));

fn run_checks(channel: &Channel, checks: &[Check]) {
    let mut failed = 0;
    for (name, check) in checks {
        let ok = std::panic::catch_unwind(|| check(channel)).is_ok();
        println!("{} {name}", if ok { "ok  " } else { "FAIL" });
        failed += !ok as i32;
    }
    std::process::exit(failed);
}

fn request(program: &str, args: &[&str]) -> Request {
    Request {
        program: program.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        env: BTreeMap::new(),
    }
}

fn null() -> OwnedFd {
    File::options()
        .read(true)
        .write(true)
        .open("/dev/null")
        .unwrap()
        .into()
}

fn start(channel: &Channel, program: &str, args: &[&str]) -> (Process, std::io::PipeReader) {
    start_request(channel, &request(program, args))
}

fn start_request(channel: &Channel, request: &Request) -> (Process, std::io::PipeReader) {
    let (reader, writer) = std::io::pipe().unwrap();
    let null = null();
    let mut process = channel
        .start(
            request,
            [null.as_fd(), writer.as_fd(), std::io::stderr().as_fd()],
            &[],
        )
        .unwrap();
    let status = process.next_status().unwrap();
    assert!(
        matches!(status, Some(Status::Started { .. })),
        "{}: {status:?}",
        request.program
    );
    (process, reader)
}

fn run(channel: &Channel, program: &str, args: &[&str]) -> (String, i32) {
    run_request(channel, &request(program, args))
}

fn run_request(channel: &Channel, request: &Request) -> (String, i32) {
    let (mut process, mut reader) = start_request(channel, request);
    let mut out = String::new();
    reader.read_to_string(&mut out).unwrap();
    match process.next_status().unwrap() {
        Some(Status::Exited { wait_status }) => (out, wait_status),
        other => panic!("{other:?}"),
    }
}

fn refused(channel: &Channel, request: Request) -> String {
    let null = null();
    let mut process = channel.start(&request, [null.as_fd(); 3], &[]).unwrap();
    match process.next_status().unwrap() {
        Some(Status::Refused { reason }) => reason,
        other => panic!("not refused: {other:?}"),
    }
}

fn read_line(out: &mut impl Read) -> String {
    let mut line = Vec::new();
    let mut byte = [0];
    while out.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    String::from_utf8(line).unwrap()
}

fn field(status: &str, name: &str) -> String {
    let line = status
        .lines()
        .find(|l| l.starts_with(&format!("{name}:")))
        .expect(name);
    line.split_once(':')
        .unwrap()
        .1
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn caps(status: &str, set: &str) -> u64 {
    u64::from_str_radix(&field(status, set), 16).unwrap()
}

fn assert_caps(status: &str, expected: u64) {
    for set in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
        assert_eq!(caps(status, set), expected, "{set}");
    }
    assert_eq!(field(status, "NoNewPrivs"), "1");
}

fn exact_capabilities(channel: &Channel) {
    let (status, exit) = run(channel, "probe", &["status"]);
    assert_eq!(exit, 0);
    assert_eq!(field(&status, "Uid"), format!("{UID} {UID} {UID} {UID}"));
    assert_eq!(field(&status, "Gid"), format!("{GID} {GID} {GID} {GID}"));
    assert_eq!(field(&status, "Groups"), format!("{GID} {EXTRA_GROUP}"));
    assert_caps(&status, 1 << 2 | 1 << 19);
}

fn limited_root(channel: &Channel) {
    let (status, _) = run(channel, "rooted", &["status"]);
    assert_eq!(field(&status, "Uid"), "0 0 0 0");
    assert_eq!(field(&status, "Groups"), "");
    for set in ["CapPrm", "CapEff", "CapBnd"] {
        assert_eq!(caps(&status, set), 1 << 17, "{set}");
    }
    assert_eq!(field(&status, "NoNewPrivs"), "1");
}

fn no_ambient_capabilities(channel: &Channel) {
    let (status, _) = run(channel, "modest", &["status"]);
    assert_caps(&status, 0);
    let reason = refused(channel, request("private", &["status"]));
    assert!(
        reason.ends_with("this kernel gives only to root: dac_read_search"),
        "{reason}"
    );
}

fn optional_capabilities(channel: &Channel) {
    let (status, _) = run(channel, "roomy", &["status"]);
    assert_caps(&status, 1 << 2 | 1 << 19);
}

fn substitute_capabilities(channel: &Channel) {
    let (status, _) = run(channel, "fallback", &["status"]);
    assert_caps(&status, 1 << 13);
}

/// Effective uid 0 has to survive exec, and setuid files that it runs must not lift its limits.
fn setuid_entry(channel: &Channel) {
    for args in [&["status"][..], &["run", "/opt/t/setuid"]] {
        let (status, _) = run(channel, "owner", args);
        assert_eq!(field(&status, "Uid"), format!("{UID} 0 0 0"));
        assert_eq!(field(&status, "Gid"), format!("{GID} {GID} {GID} {GID}"));
        for set in ["CapPrm", "CapEff", "CapBnd"] {
            assert_eq!(caps(&status, set), 1 << 2, "{set}");
        }
    }
}

fn required_capabilities(channel: &Channel) {
    let reason = refused(channel, request("needy", &["status"]));
    assert!(reason.ends_with(": sys_module"), "{reason}");
}

/// Only setuid entries carry nd-manager's marker: SECBIT_NOROOT_LOCKED set while SECBIT_NOROOT stays clear. Those run
/// with effective uid 0 and so without no_new_privs; the marker is how their helper code tells our privileged start
/// from an unprivileged exec of a setuid file. No netdata entry (go.d's shape included), nor a root one, carries it.
fn securebits_marker(channel: &Channel) {
    const NOROOT: u64 = 1 << 0;
    const NOROOT_LOCKED: u64 = 1 << 1;
    let marked = |program| {
        let (status, _) = run(channel, program, &["status"]);
        let bits =
            u64::from_str_radix(field(&status, "Securebits").trim_start_matches("0x"), 16).unwrap();
        bits & NOROOT_LOCKED != 0 && bits & NOROOT == 0
    };
    // "owner" is the one setuid entry whose program plays "status" (the real ndsudo, also setuid, does not).
    assert!(marked("owner"), "a setuid entry must carry the marker");
    // The marker is tied to the setuid user, not to no_new_privs, so a netdata entry (go.d.plugin's shape) and a
    // root one must both lack it.
    for program in ["probe", "plain", "rooted"] {
        assert!(!marked(program), "{program} must not carry the marker");
    }
}

fn agent_is_plain(_: &Channel) {
    let status = programs::own_status();
    assert_eq!(field(&status, "Uid"), format!("{UID} {UID} {UID} {UID}"));
    for set in ["CapInh", "CapPrm", "CapEff", "CapAmb"] {
        assert_eq!(caps(&status, set), 0, "{set}");
    }
}

/// The Agent stands for one whose children use sudo: becoming root is worth nothing without root's capabilities.
fn setuid_files(channel: &Channel) {
    let program = format!("{HOME}/setuid");
    let output = std::process::Command::new(&program).arg("status").output();
    let status = String::from_utf8(output.unwrap().stdout).unwrap();
    assert_eq!(field(&status, "Uid"), format!("{UID} 0 0 0"));
    assert!(caps(&status, "CapEff").count_ones() > 5, "{status}");

    let (status, _) = run(channel, "plain", &["run", &program]);
    assert_eq!(field(&status, "Uid"), format!("{UID} {UID} {UID} {UID}"));
    assert_caps(&status, 0);
}

/// Shows why the manager cannot prevent this for a program, and that the program itself can.
fn inherited_capabilities(channel: &Channel) {
    let split = |mode| {
        let (out, _) = run(channel, "private", &["child-status", mode]);
        let (own, child) = out.split_once("--\n").unwrap();
        (own.to_string(), child.to_string())
    };
    let (own, child) = split("shared");
    assert_caps(&own, 1 << 2);
    assert_caps(&child, 1 << 2);
    let (own, child) = split("private");
    assert_eq!(caps(&own, "CapEff"), 1 << 2);
    assert_eq!(caps(&child, "CapEff"), 0);
    assert_eq!(caps(&child, "CapPrm"), 0);
}

fn stdio(channel: &Channel) {
    let (in_reader, mut in_writer) = std::io::pipe().unwrap();
    let (mut out_reader, out_writer) = std::io::pipe().unwrap();
    let _process = channel
        .start(
            &request("plain", &["cat"]),
            [
                in_reader.as_fd(),
                out_writer.as_fd(),
                std::io::stderr().as_fd(),
            ],
            &[],
        )
        .unwrap();
    drop((in_reader, out_writer));
    in_writer.write_all(b"FUNCTION x\n").unwrap();
    drop(in_writer);
    let mut out = String::new();
    // Ends only if no other process kept a copy of either pipe.
    out_reader.read_to_string(&mut out).unwrap();
    assert_eq!(out, "FUNCTION x\n");
}

fn exit_status(channel: &Channel) {
    assert_eq!(run(channel, "plain", &["exit", "3"]).1, 3 << 8);
}

fn descriptors(channel: &Channel) {
    assert_eq!(run(channel, "plain", &["fds"]).0, "[0, 1, 2]\n");
    // Not even the Agent, which the main thread starts, gets what the manager's own parent left open.
    assert!(fs::symlink_metadata("/proc/self/fd/20").is_err());
}

fn extra_descriptors(channel: &Channel) {
    let (input, mut to_program) = std::io::pipe().unwrap();
    let (mut from_program, output) = std::io::pipe().unwrap();
    let null = null();
    let mut process = channel
        .start(
            &request("extra", &["copy-extra"]),
            [null.as_fd(); 3],
            &[input.as_fd(), output.as_fd()],
        )
        .unwrap();
    drop((input, output));
    assert!(matches!(
        process.next_status().unwrap(),
        Some(Status::Started { .. })
    ));
    to_program.write_all(b"through 3 and 4").unwrap();
    drop(to_program);
    let mut out = String::new();
    from_program.read_to_string(&mut out).unwrap();
    assert_eq!(out, "through 3 and 4");

    let fd = null.as_fd();
    for (program, count) in [("extra", 3), ("plain", 1), ("nested", 1)] {
        let mut process = channel
            .start(&request(program, &["fds"]), [fd; 3], &vec![fd; count])
            .unwrap();
        let status = process.next_status().unwrap();
        assert!(
            matches!(&status, Some(Status::Refused { reason }) if reason.contains("extra descriptors")),
            "{program}: {status:?}"
        );
    }
}

fn clean_process(channel: &Channel) {
    let (status, _) = run(channel, "plain", &["status"]);
    assert_eq!(field(&status, "NSsid"), field(&status, "NSpid"));
    assert_eq!(caps(&status, "SigBlk"), 0);
    // The Rust runtime of the program itself ignores SIGPIPE.
    assert_eq!(caps(&status, "SigIgn"), 1 << (libc::SIGPIPE - 1));
}

fn file_limits(channel: &Channel) {
    let (status, _) = run(channel, "plain", &["status"]);
    assert_eq!(field(&status, "Umask"), "0007");
    let (soft, hard) = run(channel, "plain", &["files"])
        .0
        .trim()
        .split_once(' ')
        .map(|(soft, hard)| (soft.to_string(), hard.to_string()))
        .unwrap();
    assert!(soft == hard && soft != "100", "{soft} of {hard}");
}

fn environment(channel: &Channel) {
    let mut request = request("probe", &["env"]);
    for name in [
        "LD_PRELOAD",
        "PATH",
        "NETDATA_OTHER",
        "NETDATA_FIXED",
        "NETDATA_TEST",
        CHANNEL_ENV,
        PROGRAMS_ENV,
    ] {
        request.env.insert(name.into(), "caller".into());
    }
    let (out, _) = run_request(channel, &request);
    assert_eq!(
        out,
        "NETDATA_FIXED=manager\nNETDATA_TEST=caller\nPATH=/usr/sbin:/usr/bin:/sbin:/bin\n"
    );
}

fn service_environment(channel: &Channel) {
    let mut request = request("service", &["env"]);
    request.env.insert("DB_PASSWORD".into(), "caller".into());
    let (out, _) = run_request(channel, &request);
    assert_eq!(
        out,
        "DB_PASSWORD=administrator\nNETDATA_FIXED=manager\nNETDATA_TEST=manager\nPATH=/usr/sbin:/usr/bin:/sbin:/bin\n"
    );
    assert!(!run(channel, "plain", &["env"]).0.contains("DB_PASSWORD"));
    // The Agent also gets what changes the C library, but nothing that is for the manager.
    let has = |name| std::env::var_os(name).is_some();
    assert!(has("DB_PASSWORD") && has("LD_BIND_NOW") && has("GLIBC_TUNABLES"));
    assert!(!has("NOTIFY_SOCKET") && !has("WATCHDOG_USEC"));
}

fn directory(channel: &Channel) {
    assert_eq!(run(channel, "plain", &["cwd"]).0, format!("{HOME}\n"));
}

fn program_names(channel: &Channel) {
    let names = channel.programs();
    assert!(names.contains("apps.plugin") && names.contains("ndsudo"));
    assert!(!names.contains("helper") && names.len() == 23, "{names:?}");
    assert!(std::env::var_os(CHANNEL_ENV).is_none() && std::env::var_os(PROGRAMS_ENV).is_none());
    let (out, _) = run(channel, "nested", &["env"]);
    assert!(
        out.contains("NETDATA_MANAGER_FD=3\nNETDATA_MANAGER_PROGRAMS=helper\n"),
        "{out}"
    );
}

fn refusals(channel: &Channel) {
    assert!(refused(channel, request("/bin/sh", &[])).contains("may not start"));
    assert!(refused(channel, request("helper", &["status"])).contains("may not start"));
    assert!(refused(channel, request("probe", &["a", "b", "c"])).contains("at most 2"));
    assert!(refused(channel, request("probe", &["a\0b"])).contains("NUL"));
    assert!(refused(channel, request("program", &[])).contains("other than root"));
    assert!(refused(channel, request("missing", &[])).contains("No such file"));
    assert!(refused(channel, request(&"x".repeat(60_000), &[])).ends_with("..."));
}

fn malformed(channel: &Channel) {
    let null = null();
    let fd = null.as_fd();
    let too_large = vec![b' '; 65 * 1024];
    for data in [
        &b"{"[..],
        b"",
        b"\xff\xfe",
        b"{\"program\":\"probe\",\"uid\":0}",
        &too_large,
    ] {
        let status = channel
            .send_raw(data, [fd; 3], &[])
            .unwrap()
            .next_status()
            .unwrap();
        assert!(matches!(status, Some(Status::Refused { .. })), "{status:?}");
    }
    let valid = serde_json::to_vec(&request("probe", &["status"])).unwrap();
    for count in [0, 1, 4, 9, 253] {
        channel.send_with_fds(&valid, &vec![fd; count]).unwrap();
    }
    assert_eq!(run(channel, "plain", &["exit", "0"]).1, 0);
}

fn refused_descriptors(channel: &Channel) {
    let open = || run(channel, "inspector", &["tables", "-"]).0;
    let before = open();
    let null = null();
    let fd = null.as_fd();
    for i in 0..60 {
        refused(channel, request("needy", &[]));
        let bad = channel.send_raw(b"{", [fd; 3], &vec![fd; i]).unwrap();
        drop(bad);
        channel.send_with_fds(b"{", &vec![fd; i]).unwrap();
    }
    assert_eq!(open(), before);
}

fn program_limit(channel: &Channel) {
    let first = start(channel, "pair", &["sleep"]);
    let (mut second, _out) = start(channel, "pair", &["sleep"]);
    let reason = refused(channel, request("pair", &["sleep"]));
    assert!(reason.contains("already runs 2 times"), "{reason}");
    second.stop().unwrap();
    assert!(second.next_status().unwrap().is_some());
    assert_eq!(run(channel, "pair", &["exit", "0"]).1, 0);
    drop(first);
}

fn caller_limit(channel: &Channel) {
    let (out, _) = run(channel, "nested", &["crowd"]);
    assert_eq!(out, "the caller already runs 2 programs\n");
}

fn stopping(channel: &Channel) {
    let (mut process, mut out) = start(channel, "plain", &["stubborn"]);
    let grandchild = read_line(&mut out);
    let began = Instant::now();
    process.stop().unwrap();
    assert_eq!(
        process.next_status().unwrap(),
        Some(Status::Exited {
            wait_status: libc::SIGKILL
        })
    );
    assert!(
        began.elapsed() >= Duration::from_millis(400) && began.elapsed() < Duration::from_secs(5)
    );
    // The pipe closes only when the grandchild is gone too.
    assert_eq!(out.read(&mut [0]).unwrap(), 0, "{grandchild} is alive");
}

fn own_grace(channel: &Channel) {
    let (mut process, mut out) = start(channel, "patient", &["stubborn"]);
    read_line(&mut out);
    let began = Instant::now();
    process.stop().unwrap();
    process.next_status().unwrap();
    assert!(began.elapsed() >= Duration::from_millis(950) && GRACE < Duration::from_millis(900));
}

fn helpers(channel: &Channel) {
    let (out, _) = run(channel, "nested", &["nested"]);
    assert_caps(&out, 1 << 13);
    assert!(out.contains("may not start 'probe'"), "{out}");
}

/// The driver runs a process as another user with two files open: /dev/null and /etc/passwd.
/// They are readable only with the capabilities.
fn apps_plugin(channel: &Channel) {
    let mode = fs::metadata("/opt/t/apps.plugin")
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7000, 0);
    assert_eq!(
        open_files_of_other_user(channel, "apps.plugin"),
        "SET files = 2"
    );
}

fn open_files_of_other_user(channel: &Channel, program: &str) -> String {
    // The plugin exits when its stdin closes, so the writer stays open until the end.
    let (stdin, _keep_open) = std::io::pipe().unwrap();
    let (reader, stdout) = std::io::pipe().unwrap();
    let process = channel
        .start(
            &request(program, &["1"]),
            [stdin.as_fd(), stdout.as_fd(), null().as_fd()],
            &[],
        )
        .unwrap();
    drop(stdout);
    let mut lines = BufReader::new(reader).lines().map(|l| l.unwrap());
    lines
        .find(|l| l.starts_with("BEGIN user.other_fds_open "))
        .expect("no data for the other user");
    let files = lines.next().unwrap();
    process.stop().unwrap();
    files
}

fn ndsudo(channel: &Channel) {
    let (out, exit) = run(channel, "ndsudo", &["--test", "nvme-list"]);
    println!("     ndsudo --test: exit {exit}, {}", out.trim());
    let (out, exit) = run(channel, "ndsudo", &["nvme-list"]);
    assert_eq!(exit, 0, "{out}");
    assert!(
        out.contains("fake nvme uid 0 args list --output-format=json"),
        "{out}"
    );
}

/// tegrastats takes its control pipe as fd 3 and its status pipe as fd 4.
fn tegrastats(channel: &Channel) {
    let (control, _keep_open) = std::io::pipe().unwrap();
    let (mut answers, status) = std::io::pipe().unwrap();
    let null = null();
    let _process = channel
        .start(
            &request("ndsudo", &["tegrastats"]),
            [null.as_fd(), null.as_fd(), std::io::stderr().as_fd()],
            &[control.as_fd(), status.as_fd()],
        )
        .unwrap();
    drop((control, status));
    let mut out = String::new();
    answers.read_to_string(&mut out).unwrap();
    assert_eq!(out, "NDSUP1 started\nNDSUP1 cleaned 0\n");
}
