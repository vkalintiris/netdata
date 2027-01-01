// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs the daemon, each time with directories of its own. None listens on a port, sends a report anywhere but
//! to the test, or needs root.

// the daemon of these tests listens on sockets of Unix and gets its signals; `windows.rs` is for the other system
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use nd_cli::ask;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

#[path = "daemon/alerts.rs"]
mod alerts;
#[path = "daemon/cloud.rs"]
mod cloud;
#[path = "daemon/extras.rs"]
mod extras;
#[path = "daemon/gaps.rs"]
mod gaps;
#[path = "daemon/kept.rs"]
mod kept;
#[cfg(target_os = "linux")]
#[path = "daemon/linux.rs"]
mod linux;
#[cfg(target_os = "macos")]
#[path = "daemon/macos.rs"]
mod macos;
#[path = "daemon/mcp.rs"]
mod mcp;
#[path = "daemon/signals.rs"]
mod signals;
#[path = "daemon/streaming.rs"]
mod streaming;

const PATIENCE: Duration = Duration::from_secs(60);
/// Nothing listens there, if a report would ever be sent against the rules.
const NOWHERE: &str = "http://127.0.0.1:1/";
const NO_CLOUD: &str = "https://127.0.0.1:1";

fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(start.elapsed() < PATIENCE, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The directories of one agent.
struct Agent {
    dir: tempfile::TempDir,
    reports: String,
    /// The certificates that it trusts, instead of those of the system.
    trusted: Option<PathBuf>,
}

impl Agent {
    fn new() -> Self {
        Self::with_reports("off", NOWHERE)
    }

    fn with_reports(mode: &str, url: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in [
            "etc", "stock", "data", "plugins", "web", "cache", "lib", "log", "run",
        ] {
            fs::create_dir(at(name)).unwrap();
        }
        let script = at("plugins/system-info.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nenv > '{}'\necho NETDATA_SYSTEM_ARCHITECTURE=test-machine\n",
                at("environment").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let root = dir.path().display();
        let conf = format!(
            "[global]\n crash reports = {mode}\n hostname = tester\n\
             [directories]\n config = {root}/etc\n stock config = {root}/stock\n stock data = {root}/data\n \
             plugins = {root}/plugins\n web = {root}/web\n cache = {root}/cache\n lib = {root}/lib\n log = {root}/log\n \
             home = {root}\n registry = {root}/lib/registry\n\
             [web]\n bind to = unix:{root}/run/web.sock\n\
             [statsd]\n bind to = unix:{root}/run/statsd.sock\n"
        );
        fs::write(at("etc/netdata.conf"), conf).unwrap();
        // it trusts nobody, and the address that is used when none is given is not the real one
        fs::create_dir(at("nobody.d")).unwrap();
        // not empty: the client for reports needs one
        let nobody = rcgen::generate_simple_self_signed(["nobody".to_owned()]).unwrap();
        fs::write(at("nobody.pem"), nobody.cert.pem()).unwrap();
        fs::create_dir(at("lib/cloud.d")).unwrap();
        fs::set_permissions(at("lib/cloud.d"), fs::Permissions::from_mode(0o770)).unwrap();
        let cloud = format!("[global]\n url = {NO_CLOUD}\n");
        fs::write(at("lib/cloud.d/cloud.conf"), cloud).unwrap();
        Self {
            dir,
            reports: url.to_owned(),
            trusted: None,
        }
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The bus of the test, not that of the machine.
    fn bus(&self) -> String {
        format!("unix:path={}", self.at("bus").display())
    }

    /// A script in the directory of the plugins.
    fn program(&self, name: &str, script: &str) -> PathBuf {
        let file = self.at("plugins").join(name);
        fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    /// More lines for netdata.conf.
    fn configure(&self, lines: &str) {
        let file = self.at("etc/netdata.conf");
        let conf = fs::read_to_string(&file).unwrap();
        fs::write(file, conf + lines).unwrap();
    }

    /// The JSON of an answer; null when there is none.
    fn json(&self, path: &str) -> serde_json::Value {
        serde_json::from_str(&self.get(path).1).unwrap_or_default()
    }

    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap_or_default()
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("NETDATA_RUN_DIR", self.at("run"))
            .env("DBUS_SYSTEM_BUS_ADDRESS", self.bus())
            .env("NETDATA_CRASH_REPORTS_URL", &self.reports)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // each replaces only its own default: without the second, the authorities of the system stay trusted
        let nobody = self.at("nobody.pem");
        command
            .env("SSL_CERT_FILE", self.trusted.as_ref().unwrap_or(&nobody))
            .env("SSL_CERT_DIR", self.at("nobody.d"));
        if self.reports == NOWHERE {
            command.env("DISABLE_TELEMETRY", "1");
        }
        command
    }

    fn daemon(&self) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_netdata"));
        command
            .arg("-c")
            .arg(self.at("etc/netdata.conf"))
            .arg("-P")
            .arg(self.at("run/netdata.pid"));
        command
    }

    fn spawn(&self) -> Running<'_> {
        Running {
            agent: self,
            child: self.daemon().arg("-D").spawn().unwrap(),
        }
    }

    /// Starts it and waits until it answers.
    fn start(&self) -> Running<'_> {
        let mut running = self.spawn();
        wait_for("the daemon to be ready", || {
            let ended = running.child.try_wait().unwrap();
            assert!(ended.is_none(), "it ended: {ended:?}\n{}", self.log());
            (self.cli(&["ping"]).status.code() == Some(0)).then_some(())
        });
        running
    }

    fn log(&self) -> String {
        self.text("log/daemon.log")
    }

    /// What `netdatacli` prints, and its code.
    fn cli(&self, arguments: &[&str]) -> Output {
        let answer = ask(&self.at("run/netdata.pipe"), &arguments.join(" "));
        let text = answer
            .text
            .map(|t| t + "\n")
            .unwrap_or_default()
            .into_bytes();
        let (stdout, stderr) = match answer.informative {
            true => (text, Vec::new()),
            false => (Vec::new(), text),
        };
        Output {
            status: ExitStatus::from_raw(i32::from(answer.code) << 8),
            stdout,
            stderr,
        }
    }

    fn status(&self) -> serde_json::Value {
        serde_json::from_str(&self.text("lib/status-netdata.json")).unwrap()
    }

    fn reasons(&self) -> String {
        self.status()["agent"]["exit_reason"].to_string()
    }

    /// The head and the body of an answer of the web server.
    fn get(&self, path: &str) -> (String, String) {
        self.get_with(path, "")
    }

    /// With more headers, each with its line end.
    fn get_with(&self, path: &str, headers: &str) -> (String, String) {
        let mut stream = UnixStream::connect(self.at("run/web.sock")).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: test\r\n{headers}Connection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    /// Starts it again to hear what it says about the last run.
    fn next_start(&self) -> String {
        let before = self.log().len();
        let next = self.start();
        let log = self.log();
        assert!(next.stop(Signal::SIGTERM).success());
        log.get(before..)
            .unwrap()
            .lines()
            .find(|line| line.contains("Last exit status"))
            .map(str::to_owned)
            .unwrap_or_else(|| log[before..].to_owned())
    }
}

struct Running<'a> {
    agent: &'a Agent,
    child: Child,
}

impl Running<'_> {
    fn signal(&self, signal: Signal) {
        kill(Pid::from_raw(self.child.id() as i32), signal).unwrap();
    }

    fn wait(mut self) -> ExitStatus {
        wait_for("the daemon to end", || self.child.try_wait().unwrap())
    }

    fn stop(self, signal: Signal) -> ExitStatus {
        self.signal(signal);
        self.wait()
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        // for a test that fails; else it ended already
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            eprintln!("{}", self.agent.log());
        }
    }
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

#[test]
fn netdata_conf_has_what_is_off_but_no_password() {
    let agent = Agent::new();
    agent.configure("[plugins]\n statsd = no\n[cloud]\n proxy = http://user:sesame@127.0.0.1:1\n");
    let running = agent.start();
    let (_, conf) = agent.get("/netdata.conf");
    assert!(conf.contains("decimal detail"), "{conf}");
    assert!(
        conf.contains("proxy = http://XXXXXXXXXXX@127.0.0.1:1"),
        "{conf}"
    );
    assert!(!conf.contains("sesame"), "{conf}");
    assert!(running.stop(Signal::SIGTERM).success());
    assert!(!agent.log().contains("sesame"));
}

#[test]
fn it_serves_and_stops_cleanly() {
    let agent = Agent::new();
    let running = agent.start();

    let (head, body) = agent.get("/api/v3/me");
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(body.contains("\"auth\""), "{body}");
    let (_, conf) = agent.get("/netdata.conf");
    assert!(conf.contains("hostname = tester"), "{conf}");
    assert!(conf.contains("[registry]") && conf.contains("[statsd]"));
    // collectors add their settings when they first run, so the text can grow between the two
    wait_for("the same settings both ways", || {
        let (_, conf) = agent.get("/netdata.conf");
        (stdout(&agent.cli(&["dumpconfig"])).trim_end() == conf.trim_end()).then_some(())
    });

    assert!(stdout(&agent.cli(&["version"])).starts_with("netdata "));
    assert!(stdout(&agent.cli(&["dyncfg-tree"])).contains("\"version\""));
    let value = agent.cli(&["read-config", "netdata|global|hostname"]);
    assert_eq!(stdout(&value), "tester\n");
    let bad = agent.cli(&["nonsense"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(bad.stdout.is_empty() && !bad.stderr.is_empty());

    fs::rename(agent.at("log/daemon.log"), agent.at("log/daemon.log.1")).unwrap();
    assert_eq!(agent.cli(&["reopen-logs"]).status.code(), Some(0));
    assert!(agent.at("log/daemon.log").exists());
    running.signal(Signal::SIGHUP);
    wait_for("SIGHUP", || agent.log().contains("SIGHUP").then_some(()));

    let guid = agent.text("lib/registry/netdata.public.unique.id");
    assert_eq!(guid.trim().len(), 36);
    for (name, mode) in [
        ("lib/registry/netdata.public.unique.id", 0o444),
        ("cache/netdata-meta.db", 0o640),
        ("cache/context-meta.db", 0o640),
        ("run/netdata.pid", 0o644),
        ("run/netdata.pipe", 0o770),
        ("lib/cloud.d", 0o770),
    ] {
        let found = fs::metadata(agent.at(name)).unwrap().mode() & 0o777;
        assert_eq!(found, mode, "{name} has {found:o}");
    }
    let environment = agent.text("environment");
    for line in [
        format!("NETDATA_REGISTRY_UNIQUE_ID={}", guid.trim()),
        format!("NETDATA_LIB_DIR={}", agent.at("lib").display()),
        "NETDATA_HOSTNAME=tester".to_owned(),
        "LC_ALL=C".to_owned(),
    ] {
        assert!(
            environment.lines().any(|l| l == line),
            "{line}\n{environment}"
        );
    }

    // collectors look for this one in the environment of the daemon, which this child has as it is
    let invocation = environment
        .lines()
        .find(|l| l.starts_with("NETDATA_INVOCATION_ID="))
        .unwrap();
    let pid = running.child.id();
    if let Ok(children) = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")) {
        let inherited = children.split_whitespace().any(|child| {
            fs::read(format!("/proc/{child}/environ"))
                .is_ok_and(|e| e.split(|b| *b == 0).any(|v| v == invocation.as_bytes()))
        });
        assert!(
            inherited,
            "{invocation} is not in the children '{children}'"
        );
    }

    assert_eq!(running.stop(Signal::SIGTERM).code(), Some(0));
    assert_eq!(agent.status()["agent"]["status"], "exited");
    assert!(agent.reasons().contains("signal-terminate"));
    assert_eq!(agent.status()["host"]["architecture"], "test-machine");
    assert!(!agent.at("run/netdata.pid").exists() && !agent.at("run/netdata.pipe").exists());
    assert!(agent.next_start().contains("exit instructed"));
    assert_eq!(agent.text("lib/registry/netdata.public.unique.id"), guid);
}

#[test]
fn the_next_start_knows_how_the_last_run_ended() {
    let agent = Agent::new();

    let ended = agent.start().stop(Signal::SIGKILL);
    assert_eq!(ended.signal(), Some(9));
    let said = agent.next_start();
    assert!(said.contains("killed hard"), "{said}");

    let running = agent.start();
    // root does not open the log by its path where others can replace it, as in this directory. It tells it on stderr,
    // which goes to the log of the collectors
    let log = if nix::unistd::geteuid().is_root() {
        "log/collector.log"
    } else {
        "log/daemon.log"
    };
    let ended = running.stop(Signal::SIGSEGV);
    assert_eq!(ended.signal(), Some(11));
    let log = agent.text(log);
    assert!(log.contains("netdata dies of SIGSEGV"), "{log}");
    assert!(
        agent.reasons().contains("signal-segmentation-fault"),
        "{}",
        agent.reasons()
    );
    let said = agent.next_start();
    assert!(said.contains("deadly signal"), "{said}");

    let running = agent.start();
    assert_eq!(agent.cli(&["fatal-agent"]).status.code(), Some(255));
    assert_eq!(running.wait().code(), Some(1));
    assert!(!agent.at("run/netdata.pipe").exists());
    let said = agent.next_start();
    assert!(said.contains("fatal and exit"), "{said}");

    let running = agent.start();
    let told = agent.cli(&["shutdown-agent"]);
    assert_eq!(told.status.code(), Some(255));
    assert!(told.stdout.is_empty() && told.stderr.is_empty());
    assert_eq!(running.wait().code(), Some(0));
    assert!(agent.reasons().contains("cmd-exit"));
}

/// The times and values of one dimension that a plugin of the test collects.
fn samples(agent: &Agent) -> BTreeMap<i64, f64> {
    let (_, body) = agent.get("/api/v1/data?chart=test.chart&after=-600&format=json");
    let answer: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let rows = answer["data"].as_array().cloned().unwrap_or_default();
    rows.iter()
        .filter_map(|row| Some((row[0].as_i64()?, row[1].as_f64()?)))
        .collect()
}

#[test]
fn what_a_plugin_collects_is_answered_and_survives_a_restart() {
    let agent = Agent::new();
    let plugin = agent.program(
        "test.plugin",
        "echo \"CHART test.chart '' 'A title' things family test.context line 100 1\"\n\
         echo \"DIMENSION one '' absolute 1 10\"\n\
         echo \"CLABEL colour blue 1\"\necho CLABEL_COMMIT\n\
         while echo BEGIN test.chart && echo SET one = 425 && echo END; do sleep 1; done",
    );

    let running = agent.start();
    let before = wait_for("samples", || Some(samples(&agent)).filter(|s| s.len() > 2));
    assert!(before.values().all(|v| *v == 42.5), "{before:?}");
    let (_, contexts) = agent.get("/api/v1/context?context=test.context&options=full");
    assert!(contexts.contains("\"colour\":\"blue\""), "{contexts}");
    assert!(running.stop(Signal::SIGTERM).success());

    // now nothing collects the chart: what is known of it is what was stored
    fs::remove_file(&plugin).unwrap();
    let running = agent.start();
    let after = wait_for("the stored samples", || {
        Some(samples(&agent)).filter(|s| !s.is_empty())
    });
    for (time, value) in &before {
        assert_eq!(after.get(time), Some(value), "{time} of {after:?}");
    }
    let (_, contexts) = agent.get("/api/v1/context?context=test.context&options=full");
    assert!(contexts.contains("\"colour\":\"blue\""), "{contexts}");
    assert!(running.stop(Signal::SIGTERM).success());
}

/// Without an engine on disk: alerts and their script, machine learning, exporting, the charts of the daemon, PromQL.
#[test]
fn what_is_collected_reaches_all_who_work_with_it() {
    let agent = Agent::new();
    agent.program(
        "test.plugin",
        "echo \"CHART test.chart '' 'A title' things family test.context line 100 1\"\n\
         echo \"DIMENSION one '' absolute 1 10\"\n\
         while echo BEGIN test.chart && echo SET one = 425 && echo END; do sleep 1; done",
    );
    // it takes the place of the script that sends mail
    agent.program(
        "alarm-notify.sh",
        &format!(
            // at the start the daemon asks it with one argument what it can do
            "[ $# -gt 1 ] && echo \"$NETDATA_REGISTRY_UNIQUE_ID $7 $9\" >> '{}'",
            agent.at("notified").display()
        ),
    );
    agent.configure(
        "[db]\n db = ram\n[ml]\n enabled = yes\n[health]\n run at least every = 1s\n\
         postpone alarms during hibernation for = 0\n",
    );
    fs::create_dir(agent.at("etc/health.d")).unwrap();
    fs::write(
        agent.at("etc/health.d/test.conf"),
        "template: test_high\n on: test.context\n calc: $one\n units: things\n every: 1s\n warn: $this > 10\n \
         to: sysadmin\n",
    )
    .unwrap();
    let database = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = database.local_addr().unwrap().port();
    fs::write(
        agent.at("etc/exporting.conf"),
        format!(
            "[exporting:global]\n enabled = yes\n update every = 1s\n\
             [graphite:mine]\n enabled = yes\n destination = 127.0.0.1:{port}\n send charts matching = test.*\n"
        ),
    )
    .unwrap();
    let running = agent.start();

    let (mut stream, _) = database.accept().unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut sent = Vec::new();
    wait_for("the exporter", || {
        let mut some = [0; 4096];
        let n = stream.read(&mut some).unwrap();
        sent.extend_from_slice(&some[..n]);
        String::from_utf8_lossy(&sent)
            .contains("test.chart.one")
            .then_some(())
    });

    let raised = wait_for("the alert", || {
        let alarms = agent.json("/api/v1/alarms");
        alarms["alarms"]["test.chart.test_high"]
            .is_object()
            .then_some(alarms)
    });
    assert_eq!(
        raised["alarms"]["test.chart.test_high"]["status"],
        "WARNING"
    );
    let told = wait_for("the notification", || {
        Some(agent.text("notified")).filter(|t| t.ends_with('\n'))
    });
    let guid = agent.text("lib/registry/netdata.public.unique.id");
    assert_eq!(
        told.trim_end(),
        format!("{} test_high WARNING", guid.trim())
    );

    let info = agent.json("/api/v1/info");
    assert_eq!(info["alarms"]["warning"], 1, "{info}");
    assert_eq!(info["exporting-connectors"], "Graphite");
    assert_eq!(info["ml-info"]["enabled"], true);
    let version =
        option_env!("NETDATA_BUILD_VERSION").unwrap_or(concat!("v", env!("CARGO_PKG_VERSION")));
    assert_eq!(info["version"], version);
    wait_for("machine learning", || {
        let known = agent.json("/api/v1/ml_info");
        (known["total-dimensions"].as_u64() >= Some(1)).then_some(())
    });
    wait_for("the charts of the daemon", || {
        let charts = agent.json("/api/v1/charts");
        charts["charts"]["netdata.memory"].is_object().then_some(())
    });
    let answer = agent.json("/api/v1/query?query=test_context");
    assert_eq!(answer["status"], "success", "{answer}");
    assert_eq!(answer["data"]["result"][0]["value"][1], "42.5", "{answer}");
    assert!(running.stop(Signal::SIGTERM).success());

    // nothing is kept, and the question is still understood
    for mode in ["alloc", "none"] {
        let agent = Agent::new();
        agent.configure(&format!("[db]\n db = {mode}\n"));
        let running = agent.start();
        let answer = agent.json("/api/v1/query?query=test_context");
        assert_eq!(answer["status"], "success", "{mode}: {answer}");
        assert!(running.stop(Signal::SIGTERM).success());
    }
}

/// A wrong prefix is ignored by all, also by the collectors: else the host would have no metrics.
#[test]
fn a_wrong_host_access_prefix_is_ignored() {
    let agent = Agent::new();
    let wrong = agent.at("nohost");
    agent.configure(&format!(
        "[global]\n host access prefix = {}\n",
        wrong.display()
    ));
    let running = agent.start();
    wait_for("a chart of /proc/stat", || {
        let charts = agent.json("/api/v1/charts");
        charts["charts"]["system.cpu"].is_object().then_some(())
    });
    assert!(running.stop(Signal::SIGTERM).success());
}

#[test]
fn a_second_daemon_does_not_touch_the_first() {
    let agent = Agent::new();
    let running = agent.start();
    let status = agent.text("lib/status-netdata.json");
    assert_eq!(agent.spawn().wait().code(), Some(1));
    assert_eq!(agent.text("lib/status-netdata.json"), status);
    assert_eq!(agent.cli(&["ping"]).status.code(), Some(0));
    assert!(running.stop(Signal::SIGINT).success());
}

#[test]
fn without_a_daemon_the_client_says_so() {
    let agent = Agent::new();
    let output = agent.cli(&["ping"]);
    assert_eq!(output.status.code(), Some(255));
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(
        said.contains("Make sure the netdata service is running."),
        "{said}"
    );
}

#[test]
fn it_goes_to_the_background() {
    let agent = Agent::new();
    assert!(agent.daemon().status().unwrap().success());
    wait_for("the daemon to be ready", || {
        (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
    });
    let pid = agent.text("run/netdata.pid").trim().parse().unwrap();
    kill(Pid::from_raw(pid), Signal::SIGTERM).unwrap();
    wait_for("the daemon to end", || {
        kill(Pid::from_raw(pid), None).is_err().then_some(())
    });
    assert_eq!(agent.status()["agent"]["status"], "exited");
}

#[test]
fn a_damaged_guid_comes_back_from_the_status_file() {
    let agent = Agent::new();
    assert!(agent.start().stop(Signal::SIGTERM).success());
    let file = "lib/registry/netdata.public.unique.id";
    let guid = agent.text(file);
    fs::remove_file(agent.at(file)).unwrap();
    fs::write(agent.at(file), "damaged").unwrap();
    assert!(agent.start().stop(Signal::SIGTERM).success());
    assert_eq!(agent.text(file).trim(), guid.trim());
}

#[test]
fn a_missing_directory_is_fatal_and_the_next_start_says_so() {
    let agent = Agent::new();
    fs::remove_dir(agent.at("web")).unwrap();
    assert_eq!(agent.spawn().wait().code(), Some(1));
    fs::create_dir(agent.at("web")).unwrap();
    let said = agent.next_start();
    assert!(said.contains("fatal on start"), "{said}");
}

/// Answers one request, and gives what it said.
fn one_report(listener: &TcpListener) -> Option<String> {
    listener.set_nonblocking(true).unwrap();
    let (mut stream, _) = listener.accept().ok()?;
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut request = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let text = String::from_utf8_lossy(&request).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length: ")?
                        .parse()
                        .ok()
                })
                .unwrap_or(0usize);
            if body.len() >= length {
                break;
            }
        }
        let n = stream.read(&mut buffer).unwrap();
        assert!(n > 0, "the report ended early");
        request.extend_from_slice(&buffer[..n]);
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .unwrap();
    Some(String::from_utf8(request).unwrap())
}

#[test]
fn a_crash_is_reported_once_when_the_user_allows_it() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/events", listener.local_addr().unwrap());

    let silent = Agent::with_reports("off", &url);
    silent.start().stop(Signal::SIGSEGV);
    silent.start().stop(Signal::SIGTERM);
    assert!(one_report(&listener).is_none());

    let agent = Agent::with_reports("crashes", &url);
    agent.start().stop(Signal::SIGSEGV);
    assert!(one_report(&listener).is_none());
    for expected in [true, false] {
        let running = agent.spawn();
        let mut report = None;
        wait_for("the daemon to be ready", || {
            report = report.take().or_else(|| one_report(&listener));
            (agent.cli(&["ping"]).status.code() == Some(0)).then_some(())
        });
        assert!(running.stop(Signal::SIGTERM).success());
        assert_eq!(report.is_some(), expected);
        if let Some(report) = report {
            assert!(report.starts_with("POST /events"), "{report}");
            assert!(report.contains("deadly signal"), "{report}");
        }
    }
}
