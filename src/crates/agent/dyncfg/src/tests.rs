// SPDX-License-Identifier: GPL-3.0-or-later
//! Tests that reach into the state: what happens at the same time as a write, and random sequences.

use std::sync::{Arc, Mutex};

use nd_base::lock;
use nd_functions::{Functions, HostFunctions, Invocation, Limits, Provider, Responder};
use nd_plugin_proto as proto;
use tempfile::TempDir;

use crate::{Agent, DynCfg, Settings, message};

mod random;
mod table;
mod writes;

type Rule = Box<dyn Fn(&str) -> Option<u16> + Send + Sync>;

/// A connection of a plugin that answers at once, by a rule.
struct Plugin {
    /// The commands and their payloads.
    calls: Mutex<Vec<(String, String)>>,
    rule: Rule,
    /// What the rule gave no code for waits for an answer.
    open: Mutex<Vec<(String, Responder)>>,
}

impl Plugin {
    fn new() -> Arc<Self> {
        Self::with(|_| Some(200))
    }

    fn with(rule: impl Fn(&str) -> Option<u16> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            rule: Box::new(rule),
            open: Mutex::default(),
        })
    }

    /// The commands since the last time.
    fn calls(&self) -> Vec<String> {
        let calls = std::mem::take(&mut *lock(&self.calls));
        calls.into_iter().map(|(command, _)| command).collect()
    }
}

impl Provider for Plugin {
    fn start(&self, call: Invocation, responder: Responder) {
        let payload = call
            .payload
            .map_or_else(String::new, |p| String::from_utf8_lossy(&p).into_owned());
        lock(&self.calls).push((call.command.clone(), payload));
        match (self.rule)(&call.command) {
            Some(code) => responder.respond(message(code, "from plugin")),
            None => lock(&self.open).push((call.command, responder)),
        }
    }
}

/// A `CONFIG` line of `plugin`, through the parser.
fn feed(dyncfg: &Arc<DynCfg>, plugin: Arc<impl Provider + 'static>, line: &str) -> bool {
    let connection: Arc<dyn Provider> = plugin;
    let mut parser = proto::Parser::new(proto::Repertoire::Plugins);
    match parser.parse(line.as_bytes()) {
        Ok(Some(proto::Event::Command(proto::Command::Config(c)))) => {
            dyncfg.config(&c, &connection)
        }
        other => panic!("not a CONFIG line: {line}: {other:?}"),
    }
}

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
