// SPDX-License-Identifier: GPL-3.0-or-later
//! The supervisor with real plugins.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_process::Stdin;
use nd_process::plugins::{
    End, Handler, Lines, LinesEnd, Plugin, PluginConfig, Report, Settings, Supervisor,
};
use nd_test::wait_until_async;

use crate::support::{alive, exists, pids, spawner};

#[derive(Default)]
struct Config(HashMap<(&'static str, &'static str), &'static str>);

impl Config {
    fn get(&self, section: &str, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|((s, n), _)| *s == section && *n == name)
            .map(|(_, v)| *v)
    }
}

impl PluginConfig for Config {
    fn exists(&self, section: &str, name: &str) -> bool {
        self.get(section, name).is_some()
    }
    fn boolean(&self, section: &str, name: &str, default: bool) -> bool {
        self.get(section, name).map_or(default, |v| v == "yes")
    }
    fn seconds(&self, section: &str, name: &str, default: u32) -> u32 {
        self.get(section, name)
            .map_or(default, |v| v.parse().unwrap())
    }
    fn text(&self, section: &str, name: &str, default: &str) -> String {
        self.get(section, name).unwrap_or(default).to_owned()
    }
}

/// Counts `END` lines as collections and records what happened.
#[derive(Default)]
struct Recorder(Mutex<Vec<(String, String)>>);

impl Recorder {
    fn note(&self, plugin: &str, what: impl Into<String>) {
        self.0
            .lock()
            .unwrap()
            .push((plugin.to_owned(), what.into()));
    }

    fn of(&self, plugin: &str) -> Vec<String> {
        let all = self.0.lock().unwrap();
        all.iter()
            .filter(|(p, _)| p == plugin)
            .map(|(_, w)| w.clone())
            .collect()
    }

    fn starts(&self, plugin: &str) -> usize {
        let all = self.of(plugin);
        all.iter().filter(|what| *what == "start").count()
    }
}

impl Handler for Recorder {
    async fn serve(&self, plugin: &Plugin, lines: &mut Lines, stdin: &Stdin) -> Report {
        self.note(&plugin.name, "start");
        stdin.write_all(b"HELLO\n").await.ok();
        let mut collections = 0;
        let mut end = End::Closed;
        while let Some(line) = lines.next().await {
            let line = String::from_utf8_lossy(line).trim_end().to_owned();
            match line.as_str() {
                "END" => collections += 1,
                "DISABLE" => {
                    end = End::Disabled;
                    break;
                }
                "GARBAGE" => {
                    end = End::ProtocolError;
                    break;
                }
                _ => self.note(&plugin.name, line),
            }
        }
        if lines.end() == Some(LinesEnd::Shutdown) {
            self.note(&plugin.name, "shutdown");
        }
        Report { collections, end }
    }
}

fn plugin(dir: &Path, file: &str, script: &str) {
    let path = dir.join(file);
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Runs the plugins of these directories, and looks for new ones all the time.
fn supervise<H: Handler>(
    directories: &[&Path],
    config: impl PluginConfig,
    handler: Arc<H>,
) -> Supervisor {
    let settings = Settings {
        directories: directories.iter().map(|&path| path.to_owned()).collect(),
        scan_every: Duration::from_millis(100),
        update_every: 1,
        ipmi_by_default: true,
        environment: vec![("ND_VAR".into(), "set".into())],
    };
    Supervisor::start(spawner(), Arc::new(config), settings, handler)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_of_the_directories_that_are_plugins_run_once() {
    let (stock, user) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    plugin(stock.path(), "same.plugin", "echo stock; echo DISABLE");
    plugin(user.path(), "same.plugin", "echo user; echo DISABLE");
    plugin(stock.path(), "off.plugin", "echo never");
    plugin(stock.path(), "notaplugin.sh", "echo never");
    // left behind by an older agent
    plugin(stock.path(), "otel-signal-viewer.plugin", "echo never");

    let config = Config(HashMap::from([(("plugins", "off"), "no")]));
    let recorder = Arc::new(Recorder::default());
    let missing = stock.path().join("missing");
    let supervisor = supervise(
        &[stock.path(), user.path(), &missing],
        config,
        recorder.clone(),
    );
    wait_until_async("the plugin", || recorder.of("same").len() == 2).await;
    // a plugin added later is found by a later scan
    plugin(user.path(), "late.plugin", "echo late; echo DISABLE");
    wait_until_async("the late plugin", || recorder.of("late").len() == 2).await;
    supervisor.shutdown().await;

    // the first directory wins
    assert_eq!(recorder.of("same")[..2], ["start", "stock"]);
    assert_eq!(recorder.starts("same"), 1);
    for name in ["off", "notaplugin", "otel-signal-viewer"] {
        assert!(recorder.of(name).is_empty(), "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_gets_its_options_and_the_environment_and_is_told_to_quit() {
    let dir = tempfile::tempdir().unwrap();
    let quit = dir.path().join("quit");
    let script = format!(
        r#"read hello; echo "$hello $1 $2 $3 $ND_VAR"; echo DISABLE; read quit; echo $quit >{}"#,
        quit.display()
    );
    plugin(dir.path(), "args.plugin", &script);
    let config = Config(HashMap::from([
        (("plugin:args", "update every"), "7"),
        (("plugin:args", "command options"), "one 'two words'"),
    ]));
    let recorder = Arc::new(Recorder::default());
    let supervisor = supervise(&[dir.path()], config, recorder.clone());
    wait_until_async("the plugin to quit", || {
        std::fs::read_to_string(&quit).is_ok_and(|told| told == "QUIT\n")
    })
    .await;
    assert_eq!(recorder.of("args"), ["start", "HELLO 7 one two words set"]);
    supervisor.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_collected_runs_again_and_one_that_never_did_is_given_up() {
    let dir = tempfile::tempdir().unwrap();
    plugin(dir.path(), "data_plugin", "echo END");
    plugin(dir.path(), "fails-plugin", "exit 1");
    plugin(dir.path(), "bad.plugin", "echo GARBAGE; read x; read x");
    let recorder = Arc::new(Recorder::default());
    let supervisor = supervise(&[dir.path()], Config::default(), recorder.clone());
    wait_until_async("all of them", || {
        recorder.starts("data") >= 3 && recorder.starts("fails") > 0 && recorder.starts("bad") > 0
    })
    .await;
    supervisor.shutdown().await;
    assert_eq!(recorder.starts("fails"), 1);
    assert_eq!(recorder.starts("bad"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_the_supervisor_asks_the_plugins_to_quit_and_ends_their_groups() {
    let dir = tempfile::tempdir().unwrap();
    let (pid_file, told) = (dir.path().join("pids"), dir.path().join("told"));
    let script = format!(
        "echo END; echo $$ >{pids}; sleep 60 & echo $! >>{pids}; while read l; do echo $l >>{told}; done; echo eof >>{told}",
        pids = pid_file.display(),
        told = told.display()
    );
    plugin(dir.path(), "stays.plugin", &script);
    let recorder = Arc::new(Recorder::default());
    let supervisor = supervise(&[dir.path()], Config::default(), recorder.clone());
    let started = pids(&pid_file, 2).await;
    supervisor.shutdown().await;
    assert_eq!(recorder.of("stays"), ["start", "shutdown"]);
    assert_eq!(std::fs::read_to_string(told).unwrap(), "HELLO\nQUIT\neof\n");
    assert!(!exists(started[0]));
    wait_until_async("the grandchild", || !alive(started[1])).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_supervisor_kills_the_plugins() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pid");
    plugin(
        dir.path(),
        "x.plugin",
        &format!("echo $$ >{}; exec sleep 60", file.display()),
    );
    let supervisor = supervise(
        &[dir.path()],
        Config::default(),
        Arc::new(Recorder::default()),
    );
    let pid = pids(&file, 1).await[0];
    drop(supervisor);
    wait_until_async("the plugin", || !exists(pid)).await;
}

/// Panics in the second run.
#[derive(Default)]
struct Panics(std::sync::atomic::AtomicU32);

impl Handler for Panics {
    async fn serve(&self, _: &Plugin, lines: &mut Lines, _: &Stdin) -> Report {
        let run = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        lines.next().await;
        assert!(run != 1, "a panic of the handler, on purpose");
        let end = if run == 0 { End::Closed } else { End::Disabled };
        Report {
            collections: 1,
            end,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panic_in_the_handler_restarts_the_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pids");
    plugin(
        dir.path(),
        "x.plugin",
        &format!(
            "echo $$ >>{}; echo line; while read l; do :; done",
            file.display()
        ),
    );
    let handler = Arc::new(Panics::default());
    let supervisor = supervise(&[dir.path()], Config::default(), handler);
    let started = pids(&file, 3).await;
    wait_until_async("the plugins", || started.iter().all(|&pid| !exists(pid))).await;
    supervisor.shutdown().await;
}

/// Panics the first time the options of a plugin are read: in its task, outside the handler.
#[derive(Default)]
struct PanicsOnce(std::sync::atomic::AtomicBool);

impl PluginConfig for PanicsOnce {
    fn exists(&self, _: &str, _: &str) -> bool {
        false
    }
    fn boolean(&self, _: &str, _: &str, default: bool) -> bool {
        default
    }
    fn seconds(&self, _: &str, _: &str, default: u32) -> u32 {
        let first = !self.0.swap(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!first, "a panic of the task of a plugin, on purpose");
        default
    }
    fn text(&self, _: &str, _: &str, default: &str) -> String {
        default.to_owned()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_whose_task_panicked_is_started_again() {
    let dir = tempfile::tempdir().unwrap();
    plugin(dir.path(), "x.plugin", "echo DISABLE");
    let recorder = Arc::new(Recorder::default());
    let supervisor = supervise(&[dir.path()], PanicsOnce::default(), recorder.clone());
    wait_until_async("the plugin", || !recorder.of("x").is_empty()).await;
    supervisor.shutdown().await;
}

/// Panics in the first run, before anything was collected.
#[derive(Default)]
struct PanicsFirst(std::sync::atomic::AtomicU32);

impl Handler for PanicsFirst {
    async fn serve(&self, _: &Plugin, lines: &mut Lines, _: &Stdin) -> Report {
        let run = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        lines.next().await;
        assert!(run != 0, "a panic of the handler, on purpose");
        Report {
            collections: 1,
            end: End::Disabled,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panic_of_the_reader_is_not_held_against_the_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pids");
    // it fails on the way out, as one that is disconnected in the middle of its work may
    plugin(
        dir.path(),
        "x.plugin",
        &format!(
            "echo $$ >>{}; echo line; while read l; do :; done; exit 1",
            file.display()
        ),
    );
    let supervisor = supervise(
        &[dir.path()],
        Config::default(),
        Arc::new(PanicsFirst::default()),
    );
    pids(&file, 2).await;
    supervisor.shutdown().await;
}
