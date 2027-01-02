// SPDX-License-Identifier: GPL-3.0-or-later
//! A pretended plugin, and a daemon over a directory of the test.

use std::fs;
use std::sync::{Arc, Mutex};

use nd_dyncfg::{Agent, DynCfg, Settings, api_command, message};
use nd_functions::{
    Access, Functions, HostFunctions, HostHooks, Invocation, Limits, Provider, Reply, Responder,
};
use nd_plugin_proto as proto;
use tempfile::TempDir;

pub(crate) const HOST: &str = "11111111-2222-3333-4444-555555555555";
pub(crate) const ADMIN: Access = Access(0x7ff);
pub(crate) const ANONYMOUS: Access = Access(0x8);
pub(crate) const SOURCE: &str =
    "method=api-bearer,role=admin,permissions=0x7ff,user=tester,ip=localhost";

pub(crate) const SINGLE: &str = "CONFIG test:single create running single /collectors/test stock 'src' \
                      'get schema update enable disable restart' 0x0 0x0";
pub(crate) const TEMPLATE: &str = "CONFIG test:tmpl create accepted template /collectors/test internal 'src' \
                        'add schema enable disable userconfig test restart' 0x0 0x0";

/// The code a plugin answers a command with.
pub(crate) type Rule = Box<dyn Fn(&str) -> Option<u16> + Send>;

pub(crate) struct Plugin {
    pub(crate) calls: Mutex<Vec<(String, String)>>,
    rule: Mutex<Rule>,
    /// Calls that wait for an answer.
    open: Mutex<Vec<Responder>>,
}

impl Plugin {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            rule: Mutex::new(Box::new(|_| Some(200))),
            open: Mutex::default(),
        })
    }

    pub(crate) fn answer(&self, rule: impl Fn(&str) -> Option<u16> + Send + 'static) {
        *self.rule.lock().unwrap() = Box::new(rule);
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        let calls = std::mem::take(&mut *self.calls.lock().unwrap());
        calls.into_iter().map(|(command, _)| command).collect()
    }
}

impl Provider for Plugin {
    fn start(&self, call: Invocation, responder: Responder) {
        let payload = call
            .payload
            .map_or_else(String::new, |p| String::from_utf8_lossy(&p).into_owned());
        self.calls
            .lock()
            .unwrap()
            .push((call.command.clone(), payload));
        match (self.rule.lock().unwrap())(&call.command) {
            Some(code) => responder.respond(message(code, "from plugin")),
            None => self.open.lock().unwrap().push(responder),
        }
    }
}

pub(crate) struct Daemon {
    pub(crate) functions: Arc<Functions>,
    pub(crate) host: Arc<HostFunctions>,
    pub(crate) dyncfg: Arc<DynCfg>,
}

/// A daemon over `dir`; a second one over the same directory is a restart.
pub(crate) fn start(dir: &TempDir) -> Daemon {
    start_with(dir, (), || {})
}

/// `asked` runs when dynamic configuration asks who the agent is.
pub(crate) fn start_with(
    dir: &TempDir,
    hooks: impl HostHooks,
    asked: impl Fn() + Send + 'static,
) -> Daemon {
    let functions = Arc::new(Functions::new(Limits::default()));
    let host = functions.host(hooks);
    // the daemon makes its library directory before anything uses it
    fs::create_dir_all(dir.path().join("lib")).unwrap();
    let dyncfg = DynCfg::new(
        Settings {
            varlib_dir: dir.path().join("lib"),
            user_config_dir: dir.path().join("etc"),
            stock_config_dir: dir.path().join("stock"),
            host: HOST.parse().unwrap(),
        },
        host.clone(),
        tokio::runtime::Handle::current(),
        move || {
            asked();
            Agent {
                machine_guid: HOST.to_string(),
                node_id: None,
                name: "h".to_string(),
            }
        },
    );
    Daemon {
        functions,
        host,
        dyncfg,
    }
}

impl Daemon {
    /// Feeds a `CONFIG` line of the plugin.
    pub(crate) fn line(&self, plugin: &Arc<Plugin>, text: &str) -> bool {
        let connection: Arc<dyn Provider> = plugin.clone();
        let mut parser = proto::Parser::new(proto::Repertoire::Plugins);
        match parser.parse(text.as_bytes()) {
            Ok(Some(proto::Event::Command(proto::Command::Config(c)))) => {
                self.dyncfg.config(&c, &connection)
            }
            other => panic!("not a CONFIG line: {other:?}"),
        }
    }

    pub(crate) async fn user(
        &self,
        access: Access,
        action: &str,
        id: &str,
        name: &str,
        body: &str,
    ) -> Reply {
        let command = match api_command(action, "/", id, name) {
            Ok(command) => command,
            Err(reply) => return reply,
        };
        let request = nd_functions::Request {
            command: command.as_bytes(),
            source: SOURCE.as_bytes(),
            access,
            timeout_s: 10,
            payload: (!body.is_empty()).then(|| body.as_bytes().to_vec()),
            ..nd_functions::Request::default()
        };
        self.functions.call(&self.host, request, &()).await
    }

    pub(crate) async fn admin(&self, action: &str, id: &str, name: &str, body: &str) -> u16 {
        self.user(ADMIN, action, id, name, body).await.status
    }

    pub(crate) async fn node(&self, id: &str) -> serde_json::Value {
        let reply = self.user(ADMIN, "tree", "", "", "").await;
        assert_eq!(reply.status, 200);
        let tree: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
        let paths = tree["tree"].as_object().unwrap();
        paths
            .values()
            .find_map(|ids| ids.get(id))
            .cloned()
            .unwrap_or_default()
    }
}

pub(crate) fn saved(dir: &TempDir, file: &str) -> Option<String> {
    fs::read_to_string(dir.path().join("lib/config").join(file)).ok()
}
