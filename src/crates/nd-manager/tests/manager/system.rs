// SPDX-License-Identifier: GPL-3.0-or-later

//! The system of a test: its files, its commands, and its service.

use super::HOME;
use super::releases::layout;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, chown};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub const CONFIG: &str = "/etc/netdata-manager";
pub const STATE: &str = "/var/lib/netdata-manager";
pub const RUN: &str = "/run/netdata-manager";
const SERVICE_LOG: &str = "/opt/t/service.log";
/// A user without any rights.
pub const NOBODY: u32 = 65534;
/// Of the Agent.
pub const NETDATA: u32 = 7001;
/// Of the downloader.
pub const FETCH: u32 = 7002;
/// Longer than anything here takes.
const LIMIT: Duration = Duration::from_secs(30);

pub fn home(name: &str) -> PathBuf {
    Path::new(HOME).join(name)
}

/// Once for all tests.
pub fn prepare() {
    fs::create_dir_all(home("releases")).unwrap();
    fs::copy("/etc/passwd", home("passwd")).unwrap();
    let group = fs::read_to_string("/etc/group").unwrap();
    fs::write(
        "/etc/group",
        format!("{group}netdata:x:{NETDATA}:\nnetdata-fetch:x:{FETCH}:\n"),
    )
    .unwrap();
}

/// The users of this system, with this entry for the downloader.
pub fn users(downloader: &str) {
    let mut passwd = fs::read_to_string(home("passwd")).unwrap();
    passwd += &format!("netdata:x:{NETDATA}:{NETDATA}::/:/bin/sh\n{downloader}");
    fs::write("/etc/passwd", passwd).unwrap();
}

pub fn empty(dir: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.is_symlink() {
            fs::remove_dir_all(&path).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
    }
}

/// As it was before the first test.
pub fn reset() {
    for dir in [CONFIG, RUN] {
        empty(dir);
        let _ = fs::remove_dir(dir);
        let _ = fs::remove_file(dir);
    }
    // This one is a mount.
    empty(STATE);
    fs::set_permissions(STATE, PermissionsExt::from_mode(0o755)).unwrap();
    let _ = fs::remove_dir_all(home("agent"));
    fs::create_dir(home("agent")).unwrap();
    chown(home("agent"), Some(NETDATA), Some(NETDATA)).unwrap();
    for name in ["behaviour", "gpu"] {
        let _ = fs::remove_file(home(name));
    }
    let _ = fs::remove_file(SERVICE_LOG);
    fs::write(home("version"), "v2.14.0").unwrap();
    users(&format!("netdata-fetch:x:{FETCH}:{FETCH}::/:/bin/sh\n"));
    programs(
        &["/proc/self/exe", "nd-manager"],
        &["/proc/self/exe", "downloader"],
    );
    times(&[]);
}

/// What the manager starts as itself, and as the downloader.
pub fn programs(manager: &[&str], downloader: &[&str]) {
    let programs = json!({"manager": manager, "downloader": downloader});
    fs::write(home("programs"), programs.to_string()).unwrap();
}

pub fn end_downloaders() {
    for pid in processes_of(FETCH) {
        // SAFETY: kill() has no memory effects.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// Those that run as this user.
pub fn processes_of(uid: u32) -> Vec<i32> {
    let entries = fs::read_dir("/proc").unwrap();
    let pids = entries.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok());
    pids.filter(|pid| {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let state = status
            .lines()
            .find_map(|line| line.strip_prefix("State:\t"));
        // X is one that its parent collects at this moment.
        let has_ended = state.is_none_or(|state| state.starts_with(['Z', 'X']));
        status.contains(&format!("\nUid:\t{uid}\t")) && !has_ended
    })
    .collect()
}

/// Changes how long the manager waits for what.
pub fn times(changes: &[(&str, u64)]) {
    let mut times = json!({"pause": 100, "restart": 200, "ask": 50, "answer": 700, "silence": 1500, "loading": 2500, "trial": 500,
        "stop": 1500, "look": 60_000, "lock": 700, "patience": 15_000, "period": 86_400_000, "retry": 1_800_000,
        "first_retry": 30_000, "longest_first_retry": 3_600_000, "spread": 3_600_000, "held": 86_400_000, "rest": 100, "save": 3_600_000});
    set(&mut times, changes);
}

/// The others stay as they are.
pub fn change_times(changes: &[(&str, u64)]) {
    let text = fs::read_to_string(home("times")).unwrap();
    set(&mut serde_json::from_str(&text).unwrap(), changes);
}

fn set(times: &mut Value, changes: &[(&str, u64)]) {
    for (name, time) in changes {
        assert!(times[*name].is_u64());
        times[*name] = json!(time);
    }
    fs::write(home("times"), times.to_string()).unwrap();
}

pub fn behave(behaviour: Option<&str>) {
    let file = home("behaviour");
    match behaviour {
        Some(text) => fs::write(file, text).unwrap(),
        None => fs::remove_file(file).unwrap(),
    }
}

pub fn show_logs() {
    for file in [PathBuf::from(SERVICE_LOG), home("agent/log")] {
        let text = fs::read_to_string(&file).unwrap_or_default();
        println!("--- {}\n{text}", file.display());
    }
}

/// This binary as another part of the test, which cannot outlive `LIMIT`.
pub fn part(args: &[&str]) -> Command {
    let mut command = Command::new("/proc/self/exe");
    command.args(args).stdin(Stdio::null());
    // SAFETY: alarm() may be called between fork and exec, and stays set.
    unsafe {
        command.pre_exec(|| {
            libc::alarm(LIMIT.as_secs() as u32 * 2);
            // As a careful administrator has it. Everybody can read what nd-manager writes nevertheless.
            libc::umask(0o077);
            Ok(())
        })
    };
    command
}

pub struct Output {
    pub code: i32,
    pub text: String,
}

impl Output {
    #[track_caller]
    pub fn is(self, code: i32, texts: &[&str]) -> Self {
        assert_eq!(self.code, code, "{}", self.text);
        for text in texts {
            assert!(self.text.contains(text), "no '{text}' in: {}", self.text);
        }
        self
    }
}

pub fn finish(mut command: Command) -> Output {
    let output = command.output().unwrap();
    let text = [output.stdout, output.stderr].concat();
    Output {
        code: output
            .status
            .code()
            .unwrap_or_else(|| 128 + output.status.signal().unwrap()),
        text: String::from_utf8(text).unwrap(),
    }
}

/// Runs a command of nd-manager.
pub fn nd(args: &[&str]) -> Output {
    finish(part(&[&["nd-manager"], args].concat()))
}

pub fn nd_as(uid: u32, args: &[&str]) -> Output {
    let mut command = part(&[&["nd-manager"], args].concat());
    command.uid(uid).gid(uid);
    finish(command)
}

pub fn update(name: &str) -> Output {
    nd(&["update", "--from", &layout(name)])
}

pub fn status() -> Value {
    let output = nd(&["status", "--json"]).is(0, &[]);
    serde_json::from_str(&output.text).unwrap_or_else(|e| panic!("{e}: {}", output.text))
}

pub fn active() -> String {
    status()["active"]["version"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

pub fn wait_for(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < LIMIT, "waited too long for: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What the Agents did, such as `start r1 -D`.
pub fn agent_log() -> Vec<String> {
    let text = fs::read_to_string(home("agent/log")).unwrap_or_default();
    text.lines().map(|l| l.trim().to_owned()).collect()
}

pub fn count(line: &str) -> usize {
    agent_log().iter().filter(|l| l.starts_with(line)).count()
}

pub fn service_log() -> String {
    let mut text = String::new();
    if let Ok(mut file) = File::open(SERVICE_LOG) {
        file.read_to_string(&mut text).unwrap();
    }
    text
}

/// A running service. The end of the test kills it.
pub struct Service(pub Child);

impl Service {
    pub fn start() -> Self {
        Self::of(part(&["nd-manager", "run", "-D"]))
    }

    pub fn of(mut command: Command) -> Self {
        let log = File::options()
            .create(true)
            .append(true)
            .open(SERVICE_LOG)
            .unwrap();
        command.stdout(log.try_clone().unwrap()).stderr(log);
        Service(command.spawn().unwrap())
    }

    /// Starts one and waits until the Agent of this version answers.
    pub fn with(version: &str) -> Self {
        let service = Self::start();
        runs(version);
        service
    }

    pub fn signal(&self, signal: libc::c_int) {
        // SAFETY: the child was not waited for, so the pid is still its own.
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, signal) }, 0);
    }

    pub fn end(&mut self) -> ExitStatus {
        let mut ended = None;
        wait_for("the end of the service", || {
            ended = self.0.try_wait().unwrap();
            ended.is_some()
        });
        ended.unwrap()
    }

    pub fn stop(mut self) {
        self.signal(libc::SIGTERM);
        assert_eq!(self.end().code(), Some(0));
        assert_eq!(count("overlap"), 0);
    }

    pub fn is_running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Waits until the Agent of this version answers.
#[track_caller]
pub fn runs(version: &str) {
    wait_for(&format!("{version} to run"), || {
        let status = status();
        status["running"]["version"] == version && status["running"]["answers"] == true
    });
}

/// Whether the trial is over and nothing is left to do.
pub fn is_settled() -> bool {
    let Ok(text) = fs::read_to_string(Path::new(STATE).join("history.json")) else {
        return false;
    };
    let history: Value = serde_json::from_str(&text).unwrap();
    history["now"]["trial"].is_null() && history["prune"] == false
}

pub fn settled() {
    wait_for("the end of the trial", is_settled);
}

/// The versions in the store.
pub fn installed() -> Vec<String> {
    let entries = fs::read_dir(Path::new(STATE).join("store/releases")).unwrap();
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .map(|name| name.rsplit_once('-').unwrap().0.to_owned())
        .collect();
    names.sort();
    names
}
