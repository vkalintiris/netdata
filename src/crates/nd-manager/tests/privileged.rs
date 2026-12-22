// SPDX-License-Identifier: GPL-3.0-or-later

//! End-to-end checks of the launcher. They need root, so `run-privileged.sh` runs them in a container; a plain
//! `cargo test` says so and runs none.
//!
//! The one binary plays every part: the test driver, the Agent, and the programs the Agent starts.

use nd_manager::client::{Channel, Process};
use nd_manager::launcher::{Account, Config, Launcher};
use nd_manager::policy::Policy;
use nd_manager::proto::{Request, Status};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{PermissionsExt, chown};
use std::os::unix::process::CommandExt;
use std::time::{Duration, Instant};

const UID: u32 = 7001;
const GID: u32 = 7002;
const EXTRA_GROUP: u32 = 7003;
const OTHER_UID: u32 = 7100;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("status") => print!("{}", fs::read_to_string("/proc/self/status").unwrap()),
        Some("env") => std::env::vars().for_each(|(k, v)| println!("{k}={v}")),
        Some("fds") => list_fds(),
        Some("cat") => drop(std::io::copy(&mut std::io::stdin(), &mut std::io::stdout()).unwrap()),
        Some("sleep") => std::thread::sleep(Duration::from_secs(600)),
        Some("exit") => std::process::exit(args[2].parse().unwrap()),
        Some("stubborn") => stubborn(),
        Some("nested") => nested(),
        Some("agent") => agent(args.get(2).map(String::as_str)),
        Some("driver") => driver(&args[2]),
        _ => println!("privileged: not run, needs root; use nd-manager/tests/run-privileged.sh"),
    }
}

fn list_fds() {
    let mut fds: Vec<i32> = fs::read_dir("/proc/self/fd")
        .unwrap()
        .map(|e| e.unwrap().file_name().to_str().unwrap().parse().unwrap())
        .collect();
    fds.sort();
    // The directory being read is itself open while it is read.
    println!("{:?}", &fds[..fds.len() - 1]);
}

/// Ignores SIGTERM and leaves a child behind that does too.
fn stubborn() {
    unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    let child = unsafe { libc::fork() };
    if child != 0 {
        println!("{child}");
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// A plugin that starts a helper through its own channel and may not start anything else.
fn nested() {
    let channel = unsafe { Channel::from_env() }.unwrap().expect("a channel");
    print!("{}", run(&channel, "helper", &["status"]).0);
    println!("{:?}", refused(&channel, request("probe", &["status"])));
}

fn driver(mode: &str) {
    let exe = std::env::current_exe().unwrap();
    let me = exe.to_str().unwrap();
    let writable = "/opt/writable/program";
    fs::create_dir_all("/opt/writable").unwrap();
    fs::copy(me, writable).unwrap();
    chown("/opt/writable", Some(UID), Some(GID)).unwrap();

    let mut passwd = File::options().append(true).open("/etc/passwd").unwrap();
    writeln!(passwd, "other:x:{OTHER_UID}:{OTHER_UID}::/:/bin/sh").unwrap();
    let mut other_user = std::process::Command::new(me)
        .arg("sleep")
        .uid(OTHER_UID)
        .gid(OTHER_UID)
        .stdin(std::process::Stdio::null())
        .stdout(File::open("/etc/passwd").unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();

    let policy = format!(
        r#"{{"programs":{{
        "agent": {{"path":"{me}","user":"netdata","max_args":9,
            "may_start":["probe","rooted","plain","nested","writable","missing","apps","apps-plain","ndsudo"]}},
        "probe": {{"path":"{me}","user":"netdata","max_args":2,"capabilities":["dac_read_search","sys_ptrace"],
            "caller_env":["NETDATA_TEST"]}},
        "rooted": {{"path":"{me}","user":"root","max_args":2,"capabilities":["sys_rawio"]}},
        "plain": {{"path":"{me}","user":"netdata","max_args":2}},
        "nested": {{"path":"{me}","user":"netdata","max_args":2,"may_start":["helper"]}},
        "helper": {{"path":"{me}","user":"netdata","max_args":2,"capabilities":["net_raw"]}},
        "writable": {{"path":"{writable}","user":"root"}},
        "missing": {{"path":"/opt/missing","user":"root"}},
        "apps": {{"path":"/opt/t/apps.plugin","user":"netdata","max_args":9,
            "capabilities":["dac_read_search","sys_ptrace"]}},
        "apps-plain": {{"path":"/opt/t/apps.plugin","user":"netdata","max_args":9}},
        "ndsudo": {{"path":"/opt/t/ndsudo","user":"setuid","max_args":9,
            "capabilities":["setuid","setgid"]}}
        }}}}"#
    );
    let mut launcher = Launcher::new(Config {
        policy: Policy::from_json(&policy).unwrap(),
        netdata: Account {
            uid: UID,
            gid: GID,
            groups: vec![EXTRA_GROUP],
        },
        env: BTreeMap::from([("PATH".into(), "/usr/sbin:/usr/bin:/sbin:/bin".into())]),
        stop_grace: Duration::from_millis(500),
    })
    .unwrap();
    let own = |fd: BorrowedFd| fd.try_clone_to_owned().unwrap();
    let stdio = [
        own(std::io::stdin().as_fd()),
        own(std::io::stdout().as_fd()),
        own(std::io::stderr().as_fd()),
    ];
    let root = launcher
        .start(&request("agent", &["agent", mode]), stdio)
        .unwrap();
    let status = launcher.run(root).unwrap();
    assert!(
        other_user.try_wait().unwrap().is_none(),
        "the launcher touched a process it did not start"
    );
    other_user.kill().unwrap();
    match mode {
        "checks" => std::process::exit((status != 0) as i32),
        // The Agent died while its plugins ran: none may survive it.
        _ => {
            assert_eq!(status, 7 << 8);
            let left = fs::read_dir("/proc").unwrap().flatten().filter(|e| {
                fs::read_to_string(e.path().join("cmdline")).is_ok_and(|c| c.contains("stubborn"))
            });
            assert_eq!(left.count(), 0, "programs outlived the Agent");
            println!("ok   nothing outlives the Agent");
        }
    }
}

fn agent(mode: Option<&str>) {
    let channel = unsafe { Channel::from_env() }.unwrap().expect("a channel");
    if mode == Some("dies") {
        let (_process, mut out) = start(&channel, "plain", &["stubborn"]);
        read_line(&mut out);
        std::process::exit(7);
    }
    type Check = (&'static str, fn(&Channel));
    let checks: [Check; 13] = [
        ("exact capabilities as netdata", exact_capabilities),
        ("root limited to its capabilities", limited_root),
        ("the Agent itself has no privileges", agent_is_plain),
        ("stdio connects caller and program", stdio),
        ("exit status is reported", exit_status),
        ("only standard descriptors are inherited", descriptors),
        ("environment comes from the manager", environment),
        ("requests outside the policy are refused", refusals),
        ("malformed requests are harmless", malformed),
        ("stopping kills the whole group", stopping),
        ("helpers start through the plugin's own channel", helpers),
        (
            "the real apps.plugin reads other users' processes",
            apps_plugin,
        ),
        ("the real ndsudo runs as root without setuid", ndsudo),
    ];
    let mut failed = 0;
    for (name, check) in checks {
        let ok = std::panic::catch_unwind(|| check(&channel)).is_ok();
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
    let (reader, writer) = std::io::pipe().unwrap();
    let null = null();
    let mut process = channel
        .start(
            &request(program, args),
            [null.as_fd(), writer.as_fd(), std::io::stderr().as_fd()],
        )
        .unwrap();
    let status = process.next_status().unwrap();
    assert!(
        matches!(status, Some(Status::Started { .. })),
        "{program}: {status:?}"
    );
    (process, reader)
}

fn run(channel: &Channel, program: &str, args: &[&str]) -> (String, i32) {
    let (mut process, mut reader) = start(channel, program, args);
    let mut out = String::new();
    reader.read_to_string(&mut out).unwrap();
    match process.next_status().unwrap() {
        Some(Status::Exited { wait_status }) => (out, wait_status),
        other => panic!("{other:?}"),
    }
}

fn refused(channel: &Channel, request: Request) -> String {
    let null = null();
    let mut process = channel.start(&request, [null.as_fd(); 3]).unwrap();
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

fn assert_caps(status: &str, expected: u64) {
    for set in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
        assert_eq!(
            u64::from_str_radix(&field(status, set), 16).unwrap(),
            expected,
            "{set}"
        );
    }
    assert_eq!(field(status, "NoNewPrivs"), "1");
}

fn exact_capabilities(channel: &Channel) {
    let (status, exit) = run(channel, "probe", &["status"]);
    assert_eq!(exit, 0);
    assert_eq!(field(&status, "Uid"), format!("{UID} {UID} {UID} {UID}"));
    assert_eq!(field(&status, "Gid"), format!("{GID} {GID} {GID} {GID}"));
    assert_eq!(field(&status, "Groups"), EXTRA_GROUP.to_string());
    assert_caps(&status, 1 << 2 | 1 << 19);
}

fn limited_root(channel: &Channel) {
    let (status, _) = run(channel, "rooted", &["status"]);
    assert_eq!(field(&status, "Uid"), "0 0 0 0");
    assert_eq!(field(&status, "Groups"), "");
    assert_caps(&status, 1 << 17);
}

fn agent_is_plain(_: &Channel) {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    assert_eq!(field(&status, "Uid"), format!("{UID} {UID} {UID} {UID}"));
    assert_caps(&status, 0);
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
}

fn environment(channel: &Channel) {
    let (out, _) = run(channel, "probe", &["env"]);
    assert_eq!(out, "PATH=/usr/sbin:/usr/bin:/sbin:/bin\n");
    for name in ["LD_PRELOAD", "PATH", "NETDATA_OTHER"] {
        let mut bad = request("probe", &["env"]);
        bad.env.insert(name.into(), "x".into());
        assert!(refused(channel, bad).contains(name));
    }
}

fn refusals(channel: &Channel) {
    assert!(refused(channel, request("/bin/sh", &[])).contains("may not start"));
    assert!(refused(channel, request("helper", &["status"])).contains("may not start"));
    assert!(refused(channel, request("probe", &["a", "b", "c"])).contains("at most 2"));
    assert!(refused(channel, request("probe", &["a\0b"])).contains("NUL"));
    assert!(refused(channel, request("writable", &[])).contains("other than root"));
    assert!(refused(channel, request("missing", &[])).contains("No such file"));
}

fn malformed(channel: &Channel) {
    let null = null();
    let fd = null.as_fd();
    for data in [&b"{"[..], b"\xff\xfe", b"{\"program\":\"probe\",\"uid\":0}"] {
        let status = channel
            .send_raw(data, [fd; 3])
            .unwrap()
            .next_status()
            .unwrap();
        assert!(matches!(status, Some(Status::Refused { .. })), "{status:?}");
    }
    let status = channel
        .send_raw(&vec![b' '; 65 * 1024], [fd; 3])
        .unwrap()
        .next_status()
        .unwrap();
    assert!(matches!(status, Some(Status::Refused { .. })), "{status:?}");
    let valid = serde_json::to_vec(&request("probe", &["status"])).unwrap();
    channel.send_with_fds(&valid, &[fd]).unwrap();
    channel.send_with_fds(&valid, &[fd; 9]).unwrap();
    assert_eq!(run(channel, "plain", &["exit", "0"]).1, 0);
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
    assert_eq!(open_files_of_other_user(channel, "apps"), "SET files = 2");
    assert_eq!(
        open_files_of_other_user(channel, "apps-plain"),
        "SET files = 0"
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
