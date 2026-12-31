// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::{Arc, mpsc};
use std::time::Duration;

use nd_functions::{
    Access, Functions, HostFunctions, Invocation, Limits, Provider, Reply, Request, Responder,
};
use nd_plugin_proto as proto;
use tempfile::TempDir;
use tracing::field::{Field, Visit};
use tracing::{Event, Metadata, Subscriber, span};

use crate::service::lock;
use crate::{Agent, Cmds, DynCfg, Settings, Status, message};

mod random;
mod table;
mod writes;

/// Accepts every command.
struct Plugin;

impl Provider for Plugin {
    fn start(&self, _call: Invocation, responder: Responder) {
        responder.respond(message(200, "ok"));
    }
}

fn config(dyncfg: &Arc<DynCfg>, line: &str) -> bool {
    let connection: Arc<dyn Provider> = Arc::new(Plugin);
    let mut parser = proto::Parser::new(proto::Repertoire::Plugins);
    match parser.parse(line.as_bytes()) {
        Ok(Some(proto::Event::Command(proto::Command::Config(c)))) => {
            dyncfg.config(&c, &connection)
        }
        other => panic!("not a CONFIG line: {other:?}"),
    }
}

const SINGLE: &str = "CONFIG test:single create running single /collectors/test stock 'src' \
                      'get enable disable' 0x0 0x0";

fn daemon(dir: &TempDir) -> (Arc<Functions>, Arc<HostFunctions>, Arc<DynCfg>) {
    let functions = Arc::new(Functions::new(Limits::default()));
    let host = functions.host(());
    let dyncfg = DynCfg::new(
        Settings {
            varlib_dir: dir.path().to_path_buf(),
            user_config_dir: dir.path().join("etc"),
            stock_config_dir: dir.path().join("stock"),
            host: uuid::Uuid::new_v4(),
        },
        host.clone(),
        tokio::runtime::Handle::current(),
        || Agent {
            machine_guid: String::new(),
            node_id: None,
            name: String::new(),
        },
    );
    (functions, host, dyncfg)
}

/// A disk that hangs holds up the answer that says "saved", and nothing else: not the plugin that is read, not a
/// question about a configuration.
#[tokio::test]
async fn a_disk_that_hangs_holds_up_only_what_it_saves() {
    let dir = TempDir::new().unwrap();
    let (functions, host, dyncfg) = daemon(&dir);
    assert!(config(&dyncfg, SINGLE));
    let (release, _): (mpsc::Sender<()>, _) = lock(&dyncfg.state).writer.hang();

    let call = |command: &'static str| {
        let (functions, host) = (functions.clone(), host.clone());
        tokio::spawn(async move {
            let request = Request {
                command: command.as_bytes(),
                access: Access(0x7ff),
                timeout_s: 10,
                ..Request::default()
            };
            functions.call(&host, request, &()).await
        })
    };
    let disable = call("config test:single disable");
    // the one worker of this runtime is free while the command waits
    while !dyncfg.is_user_disabled("test:single") {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(config(&dyncfg, "CONFIG test:single status running"));
    let get: Reply = call("config test:single get").await.unwrap();
    assert_eq!(get.status, 200);
    let file = dir.path().join("config/test%3Asingle.dyncfg");
    assert!(!disable.is_finished());
    assert!(!file.exists());

    release.send(()).unwrap();
    assert_eq!(disable.await.unwrap().status, 200);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("user_disabled=true")
    );
}

/// The priorities of the records of what users did.
#[derive(Clone, Default)]
struct Priorities(Arc<std::sync::Mutex<Vec<String>>>);

#[derive(Default)]
struct Record {
    priority: String,
    user_action: bool,
}

impl Visit for Record {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.user_action |= field.name() == "message" && {
            let text = format!("{value:?}");
            // the other test of this program does things too
            text.contains("USER ACTION") && text.contains("'test:logged'")
        };
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "priority" {
            self.priority = value.to_string();
        }
    }
}

impl Subscriber for Priorities {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut record = Record::default();
        event.record(&mut record);
        if record.user_action {
            lock(&self.0).push(record.priority);
        }
    }
}

#[tokio::test]
async fn what_a_user_does_is_logged_as_a_notice() {
    let seen = Priorities::default();
    // the record is written by whatever thread completes the command; the only subscriber of this program
    tracing::subscriber::set_global_default(seen.clone()).unwrap();
    let dir = TempDir::new().unwrap();
    let (functions, host, dyncfg) = daemon(&dir);
    assert!(config(
        &dyncfg,
        &SINGLE.replace("test:single", "test:logged")
    ));
    let request = Request {
        command: b"config test:logged disable",
        access: Access(0x7ff),
        timeout_s: 10,
        ..Request::default()
    };
    assert_eq!(functions.call(&host, request, &()).await.status, 200);
    assert_eq!(*lock(&seen.0), ["notice"]);
}

/// The plugin registers the job it accepted while the file is written: what it says then is newer than its answer.
#[tokio::test]
async fn what_the_plugin_says_during_a_write_stands() {
    let dir = TempDir::new().unwrap();
    let (functions, host, dyncfg) = daemon(&dir);
    assert!(config(
        &dyncfg,
        "CONFIG test:tmpl create accepted template /collectors/test internal 'src' 'add' 0x0 0x0",
    ));
    let (release, _) = lock(&dyncfg.state).writer.hang();
    // an id too long for a file name: the write fails
    let name = "n".repeat(300);
    let id = format!("test:tmpl:{name}");
    let add = {
        let (functions, host) = (functions.clone(), host.clone());
        let command = format!("config test:tmpl add {name}");
        tokio::spawn(async move {
            let request = Request {
                command: command.as_bytes(),
                access: Access(0x7ff),
                timeout_s: 10,
                payload: Some(b"{}".to_vec()),
                ..Request::default()
            };
            functions.call(&host, request, &()).await
        })
    };
    while !dyncfg.exists(&id) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let line = format!(
        "CONFIG {id} create running job /collectors/test dyncfg 'src' 'get restart' 0x0 0x0"
    );
    assert!(config(&dyncfg, &line));
    release.send(()).unwrap();
    assert_eq!(add.await.unwrap().status, 500);
    let state = lock(&dyncfg.state);
    let job = &state.nodes[&id];
    assert_eq!(job.current.status, Status::Running);
    assert!(job.cmds.contains(Cmds::RESTART));
}

/// The C daemon refuses only white space and `'` in an id.
#[tokio::test]
async fn an_id_that_only_we_refuse_does_not_end_the_plugin() {
    let dir = TempDir::new().unwrap();
    let (_functions, _host, dyncfg) = daemon(&dir);
    let line = |id: &str| SINGLE.replace("test:single", id);
    for id in ["''", "'a\"b'", "a\u{a0}b", "a\u{1}b"] {
        assert!(config(&dyncfg, &line(id)), "{id:?}");
    }
    assert!(!dyncfg.exists("a\"b"));
    assert!(!config(&dyncfg, &line("'a b'")));
    assert!(!config(&dyncfg, &line("\"a'b\"")));
}
