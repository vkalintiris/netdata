// SPDX-License-Identifier: GPL-3.0-or-later
//! A real plugin process under the supervisor of `nd-process`.

#![allow(clippy::unwrap_used)]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_functions::{Definition, Link, Remote, Reply, Uuid};
use nd_ingest::{Connect, Outward, PluginHandler, StdinLink};
use nd_model::{ChartFlags, Host};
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
        self.seen.lock().unwrap().push(body);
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
    assert_eq!(*seen.lock().unwrap(), ["got CALL hello\n"]);
}
