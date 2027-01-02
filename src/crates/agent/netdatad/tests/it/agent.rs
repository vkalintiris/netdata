// SPDX-License-Identifier: GPL-3.0-or-later
//! An agent for a test: a daemon that runs in directories of its own. It listens on no fixed port, sends a report to nobody
//! but the test, knows no Cloud but one of the test, and needs no root.

use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
};

use nd_cli::Answer;
use nd_test::{LIMIT, in_time, wait_until, write_files};
use serde_json::Value;

#[cfg(windows)]
type Stream = std::net::TcpStream;
#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;

/// Nothing listens there, if a report would ever be sent against the rules.
const NOWHERE: &str = "http://127.0.0.1:1/";
pub const NO_CLOUD: &str = "https://127.0.0.1:1";

/// The program. The tests for Windows are copied to a machine that built nothing: there it lies beside them.
pub fn netdata() -> PathBuf {
    let tests = std::env::current_exe().unwrap();
    let beside = tests.with_file_name("netdata.exe");
    if cfg!(windows) && beside.exists() {
        return beside;
    }
    env!("CARGO_BIN_EXE_netdata").into()
}

pub struct Agent {
    dir: tempfile::TempDir,
    reports: String,
    /// The certificates that it trusts, instead of those of the system.
    pub trusted: PathBuf,
}

impl Agent {
    pub fn new() -> Self {
        Self::with_reports("off", NOWHERE)
    }

    /// `mode` is that of `[global] crash reports`.
    pub fn with_reports(mode: &str, url: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for name in ["run", "nobody.d"] {
            fs::create_dir(at(name)).unwrap();
        }
        let [etc, stock, data, plugins, web, cache, lib, log] = [
            "etc", "stock", "data", "plugins", "web", "cache", "lib", "log",
        ]
        .map(|name| {
            fs::create_dir(at(name)).unwrap();
            at(name).display().to_string()
        });
        // that option is a list, and a path of Windows can have spaces
        let plugins = match cfg!(windows) {
            true => format!("\"{plugins}\""),
            false => plugins,
        };
        let conf = format!(
            "[global]\n crash reports = {mode}\n hostname = tester\n\
             [directories]\n config = {etc}\n stock config = {stock}\n stock data = {data}\n \
             plugins = {plugins}\n web = {web}\n cache = {cache}\n lib = {lib}\n log = {log}\n \
             home = {}\n registry = {}\n",
            dir.path().display(),
            at("lib").join("registry").display()
        );
        let of_system = if cfg!(windows) {
            format!(
                "[web]\n bind to = 127.0.0.1:0\n[statsd]\n enabled = no\n\
                 [logs]\n daemon = {}\n",
                at("log").join("daemon.log").display()
            )
        } else {
            format!(
                "[web]\n bind to = unix:{}\n[statsd]\n bind to = unix:{}\n",
                at("run/web.sock").display(),
                at("run/statsd.sock").display()
            )
        };
        // not empty: the client for reports needs one
        let nobody = rcgen::generate_simple_self_signed(["nobody".to_owned()]).unwrap();
        // the address that is used when none is given would be the real Cloud
        let cloud = format!("[global]\n url = {NO_CLOUD}\n");
        write_files(
            dir.path(),
            &[
                ("etc/netdata.conf", &(conf + &of_system)),
                ("nobody.pem", &nobody.cert.pem()),
                ("lib/cloud.d/cloud.conf", &cloud),
            ],
        );
        let agent = Self {
            reports: url.to_owned(),
            trusted: at("nobody.pem"),
            dir,
        };
        #[cfg(unix)]
        {
            set_mode(&agent.at("lib/cloud.d"), 0o770);
            let environment = agent.at("environment");
            agent.program(
                "system-info.sh",
                &format!(
                    "env > '{}'\necho NETDATA_SYSTEM_ARCHITECTURE=test-machine",
                    environment.display()
                ),
            );
        }
        agent
    }

    /// A file or directory of this agent. Those of netdata.conf are `etc`, `cache`, `lib`, `log`, `plugins`, `web`.
    pub fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The text of a file, empty when there is none.
    pub fn text(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap_or_default()
    }

    pub fn write(&self, name: &str, text: &str) {
        write_files(self.dir.path(), &[(name, text)]);
    }

    /// More lines for netdata.conf.
    pub fn configure(&self, lines: &str) {
        self.write("etc/netdata.conf", &(self.text("etc/netdata.conf") + lines));
    }

    /// Runs `program` with the environment of this agent, and without that of the test.
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        if cfg!(windows) {
            // a program does not run there without some of the others
            command.env_remove("NETDATA_PIPENAME");
        } else {
            command.env_clear().env("PATH", "/usr/bin:/bin");
        }
        // each replaces only its own default: without the second, the authorities of the system stay trusted
        command
            .env("SSL_CERT_FILE", &self.trusted)
            .env("SSL_CERT_DIR", self.at("nobody.d"))
            .env("NETDATA_RUN_DIR", self.at("run"))
            .env("NETDATA_CRASH_REPORTS_URL", &self.reports)
            // the bus of the test, not that of the machine
            .env(
                "DBUS_SYSTEM_BUS_ADDRESS",
                format!("unix:path={}", self.at("bus").display()),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if self.reports == NOWHERE {
            command.env("DISABLE_TELEMETRY", "1");
        }
        command
    }

    /// The daemon without more options: it goes to the background.
    pub fn daemon(&self) -> Command {
        let mut command = self.command(netdata());
        command
            .arg("-c")
            .arg(self.at("etc/netdata.conf"))
            .arg("-P")
            .arg(self.at("run/netdata.pid"));
        command
    }

    /// The daemon as a child of the test.
    pub fn in_foreground(&self) -> Command {
        let mut command = self.daemon();
        command.arg("-D");
        command
    }

    /// Runs the daemon and does not wait until it is ready.
    pub fn spawn(&self, command: &mut Command) -> Running<'_> {
        Running {
            agent: self,
            process: nd_test::Running::start(command),
        }
    }

    /// Starts it and waits until it answers.
    pub fn start(&self) -> Running<'_> {
        self.start_by(&mut self.in_foreground())
    }

    pub fn start_by(&self, command: &mut Command) -> Running<'_> {
        let mut running = self.spawn(command);
        wait_until("the daemon to be ready", || {
            let ended = running.ended();
            assert!(ended.is_none(), "it ended: {ended:?}");
            self.is_ready()
        });
        running
    }

    pub fn is_ready(&self) -> bool {
        self.ask("ping") == Answer::ok("pong")
    }

    pub fn log(&self) -> String {
        self.text("log/daemon.log")
    }

    /// Sends a command, as `netdatacli` does.
    pub fn ask(&self, command: &str) -> Answer {
        let (channel, command) = (nd_cli::channel(None, &self.at("run")), command.to_owned());
        // the client waits for the answer without a limit
        in_time("an answer of the daemon", move || {
            nd_cli::ask(&channel, &command)
        })
    }

    /// The status file.
    pub fn status(&self) -> Value {
        serde_json::from_str(&self.text("lib/status-netdata.json")).unwrap()
    }

    /// The machine GUID.
    pub fn guid(&self) -> String {
        let text = self.text("lib/registry/netdata.public.unique.id");
        text.trim().to_owned()
    }

    /// A connection to the web server.
    pub fn connect(&self) -> Stream {
        #[cfg(unix)]
        let stream = Stream::connect(self.at("run/web.sock"));
        #[cfg(windows)]
        let stream = Stream::connect(self.tcp_address());
        let stream = stream.unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream
    }

    /// Where the web server listens, as the daemon says it: the system chose the port.
    pub fn tcp_address(&self) -> String {
        let log = self.log();
        let (_, said) = log
            .rsplit_once("The web server listens on ")
            .unwrap_or_else(|| panic!("no address:\n{log}"));
        said.split('"').next().unwrap().to_owned()
    }

    /// The head and the body of an answer of the web server.
    pub fn get(&self, path: &str) -> (String, String) {
        self.request(&format!("GET {path}"), "", "")
    }

    /// `line` has the method and the path; `headers` each have their line end.
    pub fn request(&self, line: &str, headers: &str, body: &str) -> (String, String) {
        exchange(self.connect(), line, headers, body)
    }
}

/// Values by their times.
#[cfg(unix)]
type Samples = std::collections::BTreeMap<i64, f64>;

/// What only the tests for Unix use.
#[cfg(unix)]
impl Agent {
    /// An agent that ran once, so that its databases are there. They know only its own host.
    pub fn with_history() -> Self {
        let agent = Self::new();
        let running = agent.start();
        // a host without charts is dropped when the database is opened, and the first ones come with the next second
        wait_until("a chart", || {
            agent.json("/api/v1/charts")["charts_count"].as_u64() > Some(0)
        });
        running.stop();
        agent
    }

    /// A shell script in the directory of the plugins.
    pub fn program(&self, name: &str, script: &str) -> PathBuf {
        let name = format!("plugins/{name}");
        self.write(&name, &format!("#!/bin/sh\n{script}\n"));
        set_mode(&self.at(&name), 0o755);
        self.at(&name)
    }

    /// [`Agent::in_foreground`] with more options, by a shell that runs `first` before it.
    pub fn by_shell(&self, first: &str, options: &str) -> Command {
        let line = format!(
            "{first}; exec '{}' -c '{}' {options} -D",
            netdata().display(),
            self.at("etc/netdata.conf").display()
        );
        let mut command = self.command("/bin/sh");
        command.args(["-c", &line]);
        command
    }

    /// The text of the answer to a command that has to work.
    #[track_caller]
    pub fn told(&self, command: &str) -> String {
        let answer = self.ask(command);
        assert_eq!(answer.code, 0, "{command}: {answer:?}");
        answer.text.unwrap_or_default()
    }

    /// Why the last run ended.
    pub fn reasons(&self) -> String {
        self.status()["agent"]["exit_reason"].to_string()
    }

    /// The JSON of an answer; null when there is none.
    pub fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.get(path).1).unwrap_or_default()
    }

    /// What is known of the dimension that [`PLUGIN`] collects: times and values.
    pub fn samples(&self) -> Samples {
        self.samples_below("")
    }

    /// [`Agent::samples`] of another host.
    pub fn samples_of(&self, host: &str) -> Samples {
        self.samples_below(&format!("/host/{host}"))
    }

    fn samples_below(&self, host: &str) -> Samples {
        let path = format!("{host}/api/v1/data?chart=test.chart&after=-600&format=json");
        let answer = self.json(&path);
        let rows = answer["data"].as_array().cloned().unwrap_or_default();
        rows.iter()
            .filter_map(|row| Some((row[0].as_i64()?, row[1].as_f64()?)))
            .collect()
    }

    /// Waits for some samples, and gives them.
    #[track_caller]
    pub fn wait_for_samples(&self) -> Samples {
        nd_test::wait_for("samples", || Some(self.samples()).filter(|s| s.len() > 2))
    }

    /// Starts it again to hear what it says about the last run.
    pub fn next_start(&self) -> String {
        let before = self.log().len();
        let next = self.start();
        let log = self.log().split_off(before);
        next.stop();
        let mut lines = log.lines();
        lines
            .find(|line| line.contains("Last exit status"))
            .unwrap_or_else(|| panic!("{log}"))
            .to_owned()
    }
}

/// A daemon that the test started. It is killed when the test ends before it, and its log is shown when the test fails.
pub struct Running<'a> {
    agent: &'a Agent,
    process: nd_test::Running,
}

impl Running<'_> {
    pub fn pid(&self) -> u32 {
        self.process.id()
    }

    pub fn ended(&mut self) -> Option<ExitStatus> {
        self.process.try_wait().unwrap()
    }

    /// Waits for its end.
    #[track_caller]
    pub fn end(mut self) -> ExitStatus {
        self.process.end()
    }

    /// Stops it, as a user does.
    #[track_caller]
    pub fn stop(self) {
        #[cfg(unix)]
        self.signal(nix::sys::signal::Signal::SIGTERM);
        #[cfg(windows)]
        assert_eq!(self.agent.ask("shutdown-agent"), Answer::leaving());
        let ended = self.end();
        assert!(ended.success(), "{ended}");
    }

    #[cfg(unix)]
    pub fn signal(&self, signal: nix::sys::signal::Signal) {
        let pid = nix::unistd::Pid::from_raw(self.pid() as i32);
        nix::sys::signal::kill(pid, signal).unwrap();
    }

    /// Kills it, and waits for its end.
    pub fn kill(mut self) -> ExitStatus {
        self.process.kill().unwrap();
        self.end()
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", self.agent.log());
        }
    }
}

/// Sends a request, and gives the head and the body of its answer.
pub fn exchange(
    mut stream: impl Read + Write,
    line: &str,
    headers: &str,
    body: &str,
) -> (String, String) {
    write!(
        stream,
        "{line} HTTP/1.1\r\nHost: test\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer);
    let parts = answer.split_once("\r\n\r\n");
    let (head, body) = parts.unwrap_or_else(|| panic!("{line}: {answer}"));
    (head.to_owned(), body.to_owned())
}

#[cfg(unix)]
pub fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A plugin that collects one chart, `test.chart`, whose dimension is always 42.5, and answers one function.
#[cfg(unix)]
pub const PLUGIN: &str = "echo \"CHART test.chart '' 'A title' things family test.context line 100 1\"\n\
     echo \"DIMENSION one '' absolute 1 10\"\n\
     echo \"CLABEL colour blue 1\"\necho CLABEL_COMMIT\n\
     echo 'FUNCTION GLOBAL \"test-function\" 10 \"A test\" \"top\" \"any\" 100'\n\
     (while echo BEGIN test.chart && echo SET one = 425 && echo END; do sleep 1; done) &\n\
     while read -r word id rest; do\n\
       [ \"$word\" = FUNCTION ] && printf 'FUNCTION_RESULT_BEGIN %s 200 application/json 0\\n{\"from\":\"child\"}\\nFUNCTION_RESULT_END\\n' \"$id\"\n\
     done";
