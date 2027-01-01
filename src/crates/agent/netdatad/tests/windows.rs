// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the daemon as somebody does at a prompt of Windows, with directories of its own. It sends nothing anywhere.
#![cfg(windows)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use nd_cli::Answer;

const PATIENCE: Duration = Duration::from_secs(120);

struct Daemon {
    child: Child,
    root: PathBuf,
    port: u16,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Beside the test, when it was built on another machine.
fn program() -> PathBuf {
    let beside = std::env::current_exe()
        .unwrap()
        .with_file_name("netdata.exe");
    if beside.exists() {
        return beside;
    }
    env!("CARGO_BIN_EXE_netdata").into()
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Makes the directories, and a command that runs the daemon in them.
fn prepare(root: &Path, port: u16) -> Command {
    for name in [
        "etc",
        "stock",
        "plugins",
        "web",
        "cache",
        "lib/cloud.d",
        "log",
        "run",
    ] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    let at = root.display();
    let conf = format!(
        "[global]\n crash reports = off\n\
         [logs]\n daemon = {at}\\log\\daemon.log\n\
         [directories]\n config = {at}\\etc\n stock config = {at}\\stock\n stock data = {at}\\stock\n \
         plugins = \"{at}\\plugins\"\n web = {at}\\web\n cache = {at}\\cache\n lib = {at}\\lib\n log = {at}\\log\n \
         home = {at}\n\
         [web]\n bind to = 127.0.0.1:{port}\n\
         [statsd]\n enabled = no\n"
    );
    fs::write(root.join("etc/netdata.conf"), conf).unwrap();
    // nothing listens there
    let cloud = "[global]\n url = https://127.0.0.1:1\n";
    fs::write(root.join("lib/cloud.d/cloud.conf"), cloud).unwrap();
    let mut command = Command::new(program());
    command
        .args(["-D", "-c"])
        .arg(root.join("etc/netdata.conf"))
        .arg("-P")
        .arg(root.join("netdata.pid"))
        .env("NETDATA_RUN_DIR", root.join("run"))
        .env("DISABLE_TELEMETRY", "1")
        .env_remove("NETDATA_PIPENAME")
        .stdin(Stdio::null());
    command
}

impl Daemon {
    fn start(root: &Path) -> Self {
        let port = free_port();
        let daemon = Self {
            child: prepare(root, port).spawn().unwrap(),
            root: root.to_owned(),
            port,
        };
        let begun = Instant::now();
        while daemon.ask("ping") != Answer::ok("pong") {
            assert!(begun.elapsed() < PATIENCE, "{}", daemon.log());
            std::thread::sleep(Duration::from_millis(100));
        }
        daemon
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("log/daemon.log")).unwrap_or_default()
    }

    fn ask(&self, command: &str) -> Answer {
        nd_cli::ask(&nd_cli::channel(None, &self.root.join("run")), command)
    }

    fn get(&self, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        String::from_utf8_lossy(&answer).into_owned()
    }

    fn wait(&mut self) -> i32 {
        let begun = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code().unwrap();
            }
            assert!(begun.elapsed() < PATIENCE, "{}", self.log());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn output(command: &mut Command) -> Output {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

#[test]
fn it_answers_keeps_others_out_and_ends_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = Daemon::start(dir.path());
    assert!(daemon.get("/api/v1/info").starts_with("HTTP/1.1 200"));

    for (command, expected) in [
        ("reopen-logs", 0),
        ("reload-health", 0),
        ("read-config cloud|global|url", 0),
        ("aclk-state json", 0),
        ("no-such-command", 1),
    ] {
        let answer = daemon.ask(command);
        assert_eq!(answer.code, expected, "{command}: {answer:?}");
    }
    let pid = fs::read_to_string(dir.path().join("netdata.pid")).unwrap();
    assert_eq!(pid.trim(), daemon.child.id().to_string());

    // a second one would write into the files of the first
    let second = output(&mut prepare(dir.path(), free_port()));
    assert_eq!(second.status.code(), Some(1));
    assert_eq!(daemon.ask("ping"), Answer::ok("pong"));

    assert_eq!(daemon.ask("shutdown-agent"), Answer::leaving());
    assert_eq!(daemon.wait(), 0);
    assert!(!dir.path().join("netdata.pid").exists());
    let status = fs::read_to_string(dir.path().join("lib/status-netdata.json")).unwrap();
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["agent"]["status"], "exited");
}

#[test]
fn it_comes_back_after_it_was_killed() {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = Daemon::start(dir.path());
    let id = fs::read_to_string(dir.path().join("lib/registry/netdata.public.unique.id")).unwrap();
    daemon.child.kill().unwrap();
    daemon.wait();
    let again = Daemon::start(dir.path());
    assert!(again.get("/api/v1/info").contains(id.trim()));
}

#[test]
fn a_port_that_is_taken_fails_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let failed = output(&mut prepare(dir.path(), port));
    assert_eq!(failed.status.code(), Some(1));
}

#[test]
fn what_it_prints_gets_into_a_pipe() {
    for (arguments, text) in [
        (&["-v"][..], "netdata v"),
        (&["-h"], "-W"),
        (&["-W", "buildinfo"], "Version"),
    ] {
        let printed = output(Command::new(program()).args(arguments));
        assert!(printed.status.success(), "{arguments:?}");
        let printed = String::from_utf8_lossy(&printed.stdout);
        assert!(printed.contains(text), "{arguments:?}: {printed}");
    }
}
