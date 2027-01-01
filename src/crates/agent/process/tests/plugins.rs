// SPDX-License-Identifier: GPL-3.0-or-later
//! The supervisor with real plugins.

#![cfg(unix)]

mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use nd_process::Stdin;
use nd_process::plugins::{
    End, Handler, Lines, LinesEnd, Plugin, PluginConfig, Report, Settings, Supervisor,
};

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

#[tokio::test(flavor = "multi_thread")]
async fn plugins_are_found_run_and_given_up() {
    let stock = tempfile::tempdir().unwrap();
    let user = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let o = out.path().display().to_string();
    let s = stock.path();

    plugin(s, "args.plugin", r#"read hello; echo "$hello $1 $2 $3 $ND_VAR"; echo DISABLE; read quit; echo $quit >O/quit"#.replace('O', &o).as_str());
    plugin(s, "data_plugin", "echo END");
    plugin(s, "fails-plugin", "exit 1");
    plugin(s, "bad.plugin", "echo GARBAGE; read x; read x");
    plugin(s, "off.plugin", "echo never");
    plugin(s, "notaplugin.sh", "echo never");
    plugin(s, "otel-signal-viewer.plugin", "echo never");
    plugin(s, "same.plugin", "echo stock; echo DISABLE");
    plugin(user.path(), "same.plugin", "echo user; echo DISABLE");
    plugin(
        s,
        "stays.plugin",
        &format!(
            "echo END; echo $$ >{o}/stays; sleep 60 & echo $! >>{o}/stays; while read l; do echo $l >>{o}/told; done; echo eof >>{o}/told"
        ),
    );

    let config = Config(HashMap::from([
        (("plugins", "off"), "no"),
        (("plugin:args", "update every"), "7"),
        (("plugin:args", "command options"), "one 'two words'"),
    ]));
    let recorder = Arc::new(Recorder::default());
    let supervisor = Supervisor::start(
        spawner(),
        Arc::new(config),
        Settings {
            directories: vec![
                s.to_owned(),
                user.path().to_owned(),
                out.path().join("missing"),
            ],
            scan_every: Duration::from_millis(100),
            update_every: 1,
            ipmi_by_default: true,
            environment: vec![("ND_VAR".into(), "set".into())],
        },
        recorder.clone(),
    );

    let stays = pids(&out.path().join("stays"), 2).await;
    // data_plugin collects and exits, and is started again each update every
    wait_until("restarts", || {
        recorder.of("data").iter().filter(|w| *w == "start").count() >= 3
    })
    .await;
    // a plugin added later is found by a later scan
    plugin(user.path(), "late.plugin", "echo late; echo DISABLE");
    wait_until("the late plugin", || recorder.of("late").len() == 2).await;

    assert_eq!(recorder.of("args"), ["start", "HELLO 7 one two words set"]);
    assert_eq!(
        std::fs::read_to_string(out.path().join("quit")).unwrap(),
        "QUIT\n"
    );
    assert_eq!(recorder.of("fails"), ["start"]);
    assert_eq!(recorder.of("bad"), ["start"]);
    assert_eq!(recorder.of("same"), ["start", "stock"]);
    assert!(recorder.of("off").is_empty());
    assert!(recorder.of("notaplugin").is_empty());
    assert!(recorder.of("otel-signal-viewer").is_empty());

    supervisor.shutdown().await;
    assert_eq!(recorder.of("stays"), ["start", "shutdown"]);
    assert_eq!(
        std::fs::read_to_string(out.path().join("told")).unwrap(),
        "HELLO\nQUIT\neof\n"
    );
    assert!(!exists(stays[0]));
    wait_until("the grandchild", || !alive(stays[1])).await;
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
    let supervisor = Supervisor::start(
        spawner(),
        Arc::new(Config::default()),
        Settings {
            directories: vec![dir.path().to_owned()],
            scan_every: Duration::from_secs(60),
            update_every: 1,
            ipmi_by_default: false,
            environment: Vec::new(),
        },
        Arc::new(Recorder::default()),
    );
    let pid = pids(&file, 1).await[0];
    drop(supervisor);
    wait_until("the plugin", || !exists(pid)).await;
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
    let supervisor = Supervisor::start(
        spawner(),
        Arc::new(Config::default()),
        Settings {
            directories: vec![dir.path().to_owned()],
            scan_every: Duration::from_secs(60),
            update_every: 1,
            ipmi_by_default: false,
            environment: Vec::new(),
        },
        handler,
    );
    let started = pids(&file, 3).await;
    wait_until("the plugins", || started.iter().all(|&pid| !exists(pid))).await;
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
    let supervisor = Supervisor::start(
        spawner(),
        Arc::new(PanicsOnce::default()),
        Settings {
            directories: vec![dir.path().to_owned()],
            scan_every: Duration::from_secs(60),
            update_every: 1,
            ipmi_by_default: false,
            environment: Vec::new(),
        },
        recorder.clone(),
    );
    wait_until("the plugin", || !recorder.of("x").is_empty()).await;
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
    let supervisor = Supervisor::start(
        spawner(),
        Arc::new(Config::default()),
        Settings {
            directories: vec![dir.path().to_owned()],
            scan_every: Duration::from_secs(60),
            update_every: 1,
            ipmi_by_default: false,
            environment: Vec::new(),
        },
        Arc::new(PanicsFirst::default()),
    );
    pids(&file, 2).await;
    supervisor.shutdown().await;
}
