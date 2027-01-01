// SPDX-License-Identifier: GPL-3.0-or-later
//! A real plugin process under the supervisor of `nd-process`. The plugins are shell scripts.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_functions::{Definition, Link, Remote, Reply, Uuid};
use nd_ingest::{Connect, Outward, PluginHandler, StdinLink};
use nd_model::{Backfill, ChartFlags, Hooks, Host};
use nd_plugin_proto::command::Config;
use nd_process::plugins::{Plugin, PluginConfig, Settings, Supervisor};
use nd_process::{Spawner, StderrLimits, StderrLine, StderrLog};
use support::Daemon;

type Seen = Arc<Mutex<Vec<String>>>;

struct Out {
    remote: Arc<Remote<StdinLink>>,
    seen: Seen,
}

impl Outward for Out {
    fn function_add(&mut self, _: &Arc<Host>, d: Definition<'_>) {
        // stands for a call of the function: what we write reaches the plugin
        let call = format!("CALL {}\n", String::from_utf8_lossy(d.name));
        assert!(self.remote.link().send(call.into_bytes()));
    }
    fn function_del(&mut self, _: &Arc<Host>, _: bool, _: &[u8]) {}
    fn function_result(&mut self, _: Uuid, reply: Reply) {
        let body = String::from_utf8_lossy(&reply.body).into_owned();
        let told = format!("{} {body}", reply.status);
        self.seen.lock().unwrap().push(told);
    }
    fn function_progress(&mut self, _: Uuid, _: u64, _: u64) {}
    fn config(&mut self, _: &Config<'_>) -> bool {
        true
    }
    fn stream_path(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn ml_model(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn claimed_id(&mut self, _: &Arc<Host>, _: Option<Uuid>) {}
}

struct Daemonside(Seen);

impl Connect for Daemonside {
    type Out = Out;
    fn connect(&self, _: &Plugin, remote: &Arc<Remote<StdinLink>>) -> Out {
        Out {
            remote: remote.clone(),
            seen: self.0.clone(),
        }
    }
}

struct Defaults;
impl PluginConfig for Defaults {
    fn exists(&self, _: &str, _: &str) -> bool {
        false
    }
    fn boolean(&self, _: &str, _: &str, default: bool) -> bool {
        default
    }
    fn seconds(&self, _: &str, _: &str, default: u32) -> u32 {
        default
    }
    fn text(&self, _: &str, _: &str, default: &str) -> String {
        default.to_owned()
    }
}

struct Silent;
impl StderrLog for Silent {
    fn line(&self, _: StderrLine<'_>) {}
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_runs_over_a_session() {
    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("x.plugin");
    std::fs::write(
        &script,
        "#!/bin/sh\n\
         echo \"CHART t.c '' T u f ctx line 1 1\"\n\
         echo 'DIMENSION a'\n\
         printf 'BEGIN t.c\\nSET a = 5\\nEND\\n'\n\
         echo \"FUNCTION GLOBAL 'hello' 10 'help'\"\n\
         read -r call\n\
         echo 'FUNCTION_RESULT_BEGIN 00000000000000000000000000000001 200 text/plain 0'\n\
         echo \"got $call\"\n\
         echo 'FUNCTION_RESULT_END'\n\
         echo DISABLE\n\
         read -r quit\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let daemon = Daemon::new();
    let seen = Seen::default();
    let handler = PluginHandler::new(daemon.hosts.clone(), Daemonside(seen.clone()));
    let supervisor = Supervisor::start(
        Spawner::new(Arc::new(Silent), StderrLimits::default()).unwrap(),
        Arc::new(Defaults),
        Settings {
            directories: vec![directory.path().to_owned()],
            scan_every: Duration::from_secs(60),
            update_every: 1,
            ipmi_by_default: false,
            environment: Vec::new(),
        },
        Arc::new(handler),
    );

    let started = Instant::now();
    let obsolete = || {
        daemon
            .localhost
            .chart_by_id("t.c")
            .is_some_and(|c| c.flags().contains(ChartFlags::OBSOLETE))
    };
    while !obsolete() {
        assert!(started.elapsed() < Duration::from_secs(20), "waiting");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    supervisor.shutdown().await;
    assert_eq!(*seen.lock().unwrap(), ["200 got CALL hello\n"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_result_that_a_plugin_does_not_end_keeps_its_error_code() {
    for (sent, answered) in [(404, 404), (200, 503)] {
        let script = format!(
            "#!/bin/sh\n\
             echo \"FUNCTION GLOBAL 'hello' 10 'help'\"\n\
             read -r call\n\
             echo 'FUNCTION_RESULT_BEGIN 00000000000000000000000000000001 {sent} text/plain 0'\n\
             echo part\n\
             exit 0\n"
        );
        let daemon = Daemon::new();
        let seen = Seen::default();
        let (_directory, supervisor) = supervised(&daemon, &script, Daemonside(seen.clone()));
        let started = Instant::now();
        while seen.lock().unwrap().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(20), "waiting");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        supervisor.shutdown().await;
        assert_eq!(seen.lock().unwrap()[0], format!("{answered} part\n"));
    }
}

const NODE: &str = "55555555-5555-5555-5555-555555555555";

/// A plugin of `script` under a supervisor, over sessions that tell `connect`.
fn supervised<C: Connect>(
    daemon: &Daemon,
    script: &str,
    connect: C,
) -> (tempfile::TempDir, Supervisor) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("x.plugin");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let supervisor = Supervisor::start(
        Spawner::new(Arc::new(Silent), StderrLimits::default()).unwrap(),
        Arc::new(Defaults),
        Settings {
            directories: vec![directory.path().to_owned()],
            scan_every: Duration::from_secs(60),
            update_every: 1,
            ipmi_by_default: false,
            environment: Vec::new(),
        },
        Arc::new(PluginHandler::new(daemon.hosts.clone(), connect)),
    );
    (directory, supervisor)
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn node(daemon: &Daemon) -> Option<Arc<Host>> {
    daemon.hosts.by_guid(&nd_model::machine_guid(NODE).unwrap())
}

/// Fails at `FUNCTION`.
struct Faulty(Arc<AtomicBool>);

struct FaultyOut(Arc<AtomicBool>);

impl Outward for FaultyOut {
    fn function_add(&mut self, _: &Arc<Host>, _: Definition<'_>) {
        self.0.store(true, Ordering::SeqCst);
        panic!("a fault on purpose");
    }
    fn function_del(&mut self, _: &Arc<Host>, _: bool, _: &[u8]) {}
    fn function_result(&mut self, _: Uuid, _: Reply) {}
    fn function_progress(&mut self, _: Uuid, _: u64, _: u64) {}
    fn config(&mut self, _: &Config<'_>) -> bool {
        true
    }
    fn stream_path(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn ml_model(&mut self, _: &Arc<Host>, _: &[u8]) {}
    fn claimed_id(&mut self, _: &Arc<Host>, _: Option<Uuid>) {}
}

impl Connect for Faulty {
    type Out = FaultyOut;
    fn connect(&self, _: &Plugin, _: &Arc<Remote<StdinLink>>) -> FaultyOut {
        FaultyOut(self.0.clone())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_panic_over_a_line_releases_the_virtual_nodes() {
    let daemon = Daemon::new();
    let panicked = Arc::new(AtomicBool::new(false));
    let script = format!(
        "#!/bin/sh\n\
         echo 'HOST_DEFINE {NODE} node'\n\
         echo 'HOST_DEFINE_END'\n\
         echo \"FUNCTION GLOBAL 'hello' 10 'help'\"\n\
         read -r quit\n"
    );
    let (_directory, supervisor) = supervised(&daemon, &script, Faulty(panicked.clone()));
    until("the panic", || panicked.load(Ordering::SeqCst)).await;
    until("the release", || !node(&daemon).unwrap().is_virtual()).await;
    supervisor.shutdown().await;
}

/// A child that lets its host go only when a task of the only worker says so: that task runs only while the worker is
/// not blocked by the claim.
struct SlowChild {
    connection: Arc<AtomicU32>,
    asked: Arc<AtomicBool>,
    release: Mutex<Receiver<()>>,
    /// The task could not run while the claim waited.
    blocked: Arc<AtomicBool>,
}

impl Hooks for SlowChild {
    fn disconnect_child(&self, host: &Arc<Host>) {
        self.asked.store(true, Ordering::SeqCst);
        let release = self.release.lock().unwrap();
        match release.recv_timeout(Duration::from_secs(10)) {
            Ok(()) => {
                host.detach(self.connection.load(Ordering::SeqCst), 1);
            }
            Err(_) => self.blocked.store(true, Ordering::SeqCst),
        }
    }
}

#[test]
fn a_claim_of_the_node_of_a_child_blocks_no_worker() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let connection = Arc::new(AtomicU32::new(0));
    let asked = Arc::new(AtomicBool::new(false));
    let blocked = Arc::new(AtomicBool::new(false));
    let (release, released) = std::sync::mpsc::channel();
    let hooks = SlowChild {
        connection: connection.clone(),
        asked: asked.clone(),
        release: Mutex::new(released),
        blocked: blocked.clone(),
    };
    let daemon = Daemon::with(Backfill::New, Arc::new(hooks));
    let pin = daemon.define_child(NODE, "node");
    connection.store(pin.attach(1).unwrap(), Ordering::SeqCst);
    let host: Arc<Host> = Arc::clone(&pin);
    drop(pin);

    runtime.block_on(async {
        let script = format!(
            "#!/bin/sh\n\
             echo 'HOST_DEFINE {NODE} node'\n\
             echo 'HOST_DEFINE_END'\n\
             echo \"CHART t.c '' T u f ctx line 1 1\"\n\
             echo 'DIMENSION a'\n\
             read -r quit\n"
        );
        let (_directory, supervisor) = supervised(&daemon, &script, Daemonside(Seen::default()));
        // on the only worker
        tokio::spawn({
            let (host, asked) = (host.clone(), asked.clone());
            async move {
                until("the claim", || asked.load(Ordering::SeqCst)).await;
                // the lines of the plugin wait until the child is gone
                assert!(host.chart_by_id("t.c").is_none());
                release.send(()).unwrap();
                until("the chart", || host.chart_by_id("t.c").is_some()).await;
                assert!(host.is_virtual());
            }
        })
        .await
        .unwrap();
        supervisor.shutdown().await;
    });
    assert!(
        !blocked.load(Ordering::SeqCst),
        "the claim blocked the worker"
    );
}

struct Keeps(Arc<Mutex<Option<Arc<Remote<StdinLink>>>>>);

impl Connect for Keeps {
    type Out = Out;
    fn connect(&self, _: &Plugin, remote: &Arc<Remote<StdinLink>>) -> Out {
        *self.0.lock().unwrap() = Some(remote.clone());
        Out {
            remote: remote.clone(),
            seen: Seen::default(),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_does_not_read_keeps_a_bounded_queue() {
    let daemon = Daemon::new();
    let kept = Arc::new(Mutex::new(None));
    let (_directory, supervisor) =
        supervised(&daemon, "#!/bin/sh\nexec sleep 60\n", Keeps(kept.clone()));
    until("the run", || kept.lock().unwrap().is_some()).await;
    let remote = kept.lock().unwrap().clone().unwrap();
    let link = remote.link();
    let taken = |size: usize| {
        (0..100_000)
            .take_while(|_| link.send(vec![b'x'; size]))
            .count()
    };
    // by bytes: 64 messages of 1 MiB are too many
    assert!(taken(1 << 20) < 64);
    assert!(!link.send(b"FUNCTION x\n".to_vec()));
    assert!(link.send(b"FUNCTION_CANCEL x\n".to_vec()));
    // the end does not wait for the queue
    tokio::time::timeout(Duration::from_secs(30), supervisor.shutdown())
        .await
        .unwrap();
}
