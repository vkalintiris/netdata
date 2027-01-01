// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon serves every route of the API: an endpoint that nothing was joined to does not exist for clients.
//! It listens on a socket in a directory of its own and sends nothing anywhere.

// over a socket of Unix; the routes are the same on every system
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(60);

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(root: &Path) -> Daemon {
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
         [directories]\n config = {at}/etc\n stock config = {at}/stock\n stock data = {at}/stock\n \
         plugins = {at}/plugins\n web = {at}/web\n cache = {at}/cache\n lib = {at}/lib\n log = {at}/log\n home = {at}\n\
         [web]\n bind to = unix:{at}/run/web.sock\n\
         [statsd]\n bind to = unix:{at}/run/statsd.sock\n"
    );
    fs::write(root.join("etc/netdata.conf"), conf).unwrap();
    // nothing listens there
    let cloud = "[global]\n url = https://127.0.0.1:1\n";
    fs::write(root.join("lib/cloud.d/cloud.conf"), cloud).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_netdata"))
        .args(["-D", "-c"])
        .arg(root.join("etc/netdata.conf"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("NETDATA_RUN_DIR", root.join("run"))
        .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={at}/bus"))
        .env("DISABLE_TELEMETRY", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Daemon(child)
}

/// The whole answer, with its headers; `None` while nothing listens.
fn get(root: &Path, path: &str) -> Option<String> {
    let mut socket = UnixStream::connect(root.join("run/web.sock")).ok()?;
    socket.set_read_timeout(Some(PATIENCE)).unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    socket.write_all(request.as_bytes()).ok()?;
    let mut answer = Vec::new();
    socket.read_to_end(&mut answer).ok()?;
    Some(String::from_utf8_lossy(&answer).into_owned())
}

#[test]
fn every_route_has_a_handler() {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = start(dir.path());
    let started = Instant::now();
    while !get(dir.path(), "/api/v3/info").is_some_and(|a| a.starts_with("HTTP/1.1 200")) {
        assert!(daemon.0.try_wait().unwrap().is_none(), "the daemon ended");
        assert!(started.elapsed() < PATIENCE, "the daemon does not answer");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ask = |path: &str| get(dir.path(), path).unwrap_or_else(|| panic!("no answer to {path}"));
    assert!(ask("/api/v1/nothing").contains("Unsupported API command"));
    for route in nd_api::ROUTES {
        let version = format!("{:?}", route.version).to_lowercase();
        let path = format!("/api/{version}/{}", route.path);
        let answer = ask(&path);
        assert!(
            !answer.contains("Unsupported API command"),
            "{path}: {answer}"
        );
    }
}
