//! The daemon side of dynamic configuration as a plugin, health and a user see it.
//!
//! Lines, statuses and file contents expected here were taken from the C daemon: the same test plugin was run
//! under both, with the same requests to `/api/v1/config`.

use std::fs;
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::Duration;

use nd_dyncfg::{
    Action, Agent, Cmds, ConfigType, Configurable, Declaration, DynCfg, Request, Settings,
    SourceType, Status, api_command, message,
};
use nd_functions::{
    Access, Functions, HostFunctions, HostHooks, Invocation, Limits, Provider, Reply, Responder,
};
use nd_plugin_proto as proto;
use tempfile::TempDir;

const HOST: &str = "11111111-2222-3333-4444-555555555555";
const ADMIN: Access = Access(0x7ff);
const ANONYMOUS: Access = Access(0x8);
const SOURCE: &str = "method=api-bearer,role=admin,permissions=0x7ff,user=tester,ip=localhost";

const SINGLE: &str = "CONFIG test:single create running single /collectors/test stock 'src' \
                      'get schema update enable disable restart' 0x0 0x0";
const TEMPLATE: &str = "CONFIG test:tmpl create accepted template /collectors/test internal 'src' \
                        'add schema enable disable userconfig test restart' 0x0 0x0";

/// The code a plugin answers a command with.
type Rule = Box<dyn Fn(&str) -> Option<u16> + Send>;

struct Plugin {
    calls: Mutex<Vec<(String, String)>>,
    rule: Mutex<Rule>,
    /// Calls that wait for an answer.
    open: Mutex<Vec<Responder>>,
}

impl Plugin {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            rule: Mutex::new(Box::new(|_| Some(200))),
            open: Mutex::default(),
        })
    }

    fn answer(&self, rule: impl Fn(&str) -> Option<u16> + Send + 'static) {
        *self.rule.lock().unwrap() = Box::new(rule);
    }

    fn calls(&self) -> Vec<String> {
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

struct Daemon {
    functions: Arc<Functions>,
    host: Arc<HostFunctions>,
    dyncfg: Arc<DynCfg>,
}

/// A daemon over `dir`; a second one over the same directory is a restart.
fn start(dir: &TempDir) -> Daemon {
    start_with(dir, (), || {})
}

/// `asked` runs when dynamic configuration asks who the agent is.
fn start_with(dir: &TempDir, hooks: impl HostHooks, asked: impl Fn() + Send + 'static) -> Daemon {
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
    fn line(&self, plugin: &Arc<Plugin>, text: &str) -> bool {
        let connection: Arc<dyn Provider> = plugin.clone();
        let mut parser = proto::Parser::new(proto::Repertoire::Plugins);
        match parser.parse(text.as_bytes()) {
            Ok(Some(proto::Event::Command(proto::Command::Config(c)))) => {
                self.dyncfg.config(&c, &connection)
            }
            other => panic!("not a CONFIG line: {other:?}"),
        }
    }

    async fn user(&self, access: Access, action: &str, id: &str, name: &str, body: &str) -> Reply {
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

    async fn admin(&self, action: &str, id: &str, name: &str, body: &str) -> u16 {
        self.user(ADMIN, action, id, name, body).await.status
    }

    async fn node(&self, id: &str) -> serde_json::Value {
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

fn saved(dir: &TempDir, file: &str) -> Option<String> {
    fs::read_to_string(dir.path().join("lib/config").join(file)).ok()
}

fn without_times(text: &str) -> String {
    text.split('\n')
        .filter(|l| !l.starts_with("created=") && !l.starts_with("modified="))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Written by the C daemon for a job that a user added.
fn c_job_file(id: &str, payload: &str, user_disabled: bool) -> String {
    format!(
        "version=1\nid={id}\ntemplate=test:tmpl\nhost=11111111222233334444555555555555\n\
         path=/collectors/test\ntype=job\nsource_type=dyncfg\nsource={SOURCE}\n\
         created=1798571762884900\nmodified=1798571762884900\nsync=false\n\
         user_disabled={user_disabled}\nsaves=1\n\
         cmds=get schema update test remove enable disable restart userconfig \n\
         content_type=application/json\ncontent_length={}\n---\n{payload}",
        payload.len()
    )
}

#[tokio::test]
async fn an_added_job_is_saved_as_c_saves_it() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    plugin.calls();

    let id = "test:tmpl:we%ird/na$me|x";
    assert_eq!(
        daemon
            .admin("add", "test:tmpl", "we%ird/na$me|x", r#"{"a":1}"#)
            .await,
        200
    );
    assert_eq!(plugin.calls(), ["config test:tmpl add we%ird/na$me|x"]);
    let file = saved(&dir, "test%3Atmpl%3Awe%ird%2Fna%24me%7Cx.dyncfg").unwrap();
    assert_eq!(
        without_times(&file),
        without_times(&c_job_file(id, r#"{"a":1}"#, false))
    );
}

#[tokio::test]
async fn a_file_of_c_is_applied_when_the_plugin_registers_the_template() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("test%3Atmpl%3Aj1.dyncfg"),
        c_job_file("test:tmpl:j1", r#"{"j":1}"#, true),
    )
    .unwrap();

    let daemon = start(&dir);
    let orphan = daemon.node("test:tmpl:j1").await;
    assert_eq!(orphan["status"], "orphan");
    // C leaves a loaded orphan open to anybody
    assert_eq!(
        daemon
            .user(ANONYMOUS, "remove", "test:tmpl:j1", "", "")
            .await
            .status,
        403
    );

    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    let calls = plugin.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        [(
            "config test:tmpl add j1".to_string(),
            r#"{"j":1}"#.to_string()
        )]
    );
    plugin.calls();

    // the user had disabled it, so it is disabled again once the plugin has it
    assert!(daemon.line(
        &plugin,
        "CONFIG test:tmpl:j1 create accepted job /collectors/test dyncfg 'src' \
         'get schema update enable disable restart remove' 0x0 0x0"
    ));
    assert_eq!(plugin.calls(), ["config test:tmpl:j1 disable"]);
}

#[tokio::test]
async fn only_accepted_changes_are_saved() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));

    plugin.answer(|_| Some(400));
    assert_eq!(
        daemon
            .admin("update", "test:single", "", r#"{"a":1}"#)
            .await,
        400
    );
    assert_eq!(saved(&dir, "test%3Asingle.dyncfg"), None);

    plugin.answer(|_| Some(298));
    assert_eq!(daemon.admin("disable", "test:single", "", "").await, 298);
    let node = daemon.node("test:single").await;
    // the status is the plugin's to report
    assert_eq!(
        (&node["status"], &node["user_disabled"], &node["saves"]),
        (&"running".into(), &true.into(), &1.into())
    );
    assert!(
        saved(&dir, "test%3Asingle.dyncfg")
            .unwrap()
            .contains("user_disabled=true")
    );
}

#[tokio::test]
async fn checks_answer_as_c() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    assert!(daemon.line(&plugin, TEMPLATE));
    plugin.calls();

    let body = r#"{"a":1}"#;
    for (action, id, name, payload, status) in [
        ("get", "nothing", "", "", 404),
        ("foo", "test:single", "", "", 400),
        ("update", "test:single", "", "", 400),
        ("get", "test:single", "", body, 400),
        ("add", "test:tmpl", "a:b", body, 400),
        ("add", "test:single", "x", body, 400),
        ("remove", "test:single", "", "", 400),
    ] {
        assert_eq!(
            daemon.admin(action, id, name, payload).await,
            status,
            "{action} {id}"
        );
    }
    for (action, payload) in [("get", ""), ("update", body), ("enable", "")] {
        let reply = daemon
            .user(ANONYMOUS, action, "test:single", "", payload)
            .await;
        assert!(
            matches!(reply.status, 403 | 412),
            "{action}: {}",
            reply.status
        );
    }
    assert!(plugin.calls().is_empty());
}

#[tokio::test]
async fn ids_cannot_leave_the_directory() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    assert_eq!(daemon.admin("add", "test:tmpl", "../../x", "{}").await, 200);
    assert!(saved(&dir, "test%3Atmpl%3A..%2F..%2Fx.dyncfg").is_some());
    assert_eq!(fs::read_dir(dir.path().join("lib")).unwrap().count(), 1);
    for name in ["a b", "a'b", "a\"b", "a\nb"] {
        assert_eq!(
            daemon.admin("add", "test:tmpl", name, "{}").await,
            400,
            "{name:?}"
        );
    }
    assert!(!DynCfg::can_store(&"x".repeat(300)));
}

#[tokio::test]
async fn a_damaged_file_is_left_alone() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("test%3Asingle.dyncfg"), "not a configuration").unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    daemon.admin("disable", "test:single", "", "").await;
    assert_eq!(
        saved(&dir, "test%3Asingle.dyncfg").unwrap(),
        "not a configuration"
    );
}

/// A collector that waits for the daemon's decision before it starts a job (restore-v1).
#[tokio::test]
async fn a_waiting_job_gets_its_decision() {
    let dir = TempDir::new().unwrap();
    let registration = format!("{SINGLE} restore-v1 g1 request");
    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| Some(202));
    assert!(daemon.line(&plugin, &registration));
    let first = plugin.calls();
    assert!(
        matches!(first.as_slice(), [c] if c.starts_with("config test:single restore g1 ") && c.ends_with(" enabled file")),
        "{first:?}"
    );

    assert_eq!(
        daemon
            .admin("update", "test:single", "", r#"{"a":1}"#)
            .await,
        202
    );
    let update = plugin.calls();
    assert!(
        matches!(update.as_slice(), [c] if c.starts_with("config test:single update restore-v1 g1 ")),
        "{update:?}"
    );
    drop(daemon);

    // after a restart the saved payload goes with the decision, and a rejected one blocks the job
    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| Some(422));
    assert!(daemon.line(&plugin, &registration));
    let calls = plugin.calls.lock().unwrap().clone();
    assert!(
        matches!(calls.as_slice(), [(c, p)] if c.ends_with(" enabled saved") && p == r#"{"a":1}"#),
        "{calls:?}"
    );
    assert_eq!(daemon.node("test:single").await["status"], "failed");
    assert_eq!(daemon.admin("enable", "test:single", "", "").await, 503);
}

#[tokio::test]
async fn an_unanswered_decision_keeps_the_job_pending() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| None);
    assert!(daemon.line(&plugin, &format!("{SINGLE} restore-v1 g1 request")));
    assert_eq!(daemon.admin("restart", "test:single", "", "").await, 503);
}

/// What health does: it registers, and calls back into dynamic configuration while it answers.
struct Health {
    dyncfg: Weak<DynCfg>,
    calls: Mutex<Vec<(Action, bool)>>,
}

impl Configurable for Health {
    fn handle(&self, request: &Request<'_>) -> Reply {
        self.calls
            .lock()
            .unwrap()
            .push((request.action, request.saved));
        if let Some(dyncfg) = self.dyncfg.upgrade() {
            assert!(dyncfg.exists(request.id));
            dyncfg.status(request.id, Status::Running);
        }
        message(200, "")
    }
}

#[tokio::test]
async fn the_daemon_offers_configurations_too() {
    let dir = TempDir::new().unwrap();
    let declaration = Declaration {
        id: "health:alert:prototype",
        path: "/health/alerts/prototypes",
        status: Status::Accepted,
        config_type: ConfigType::Template,
        source_type: SourceType::Internal,
        source: "internal",
        cmds: Cmds(Cmds::ADD.0 | Cmds::SCHEMA.0 | Cmds::ENABLE.0 | Cmds::DISABLE.0),
        view_access: Access(0),
        edit_access: Access(0),
    };
    for restarted in [false, true] {
        let daemon = start(&dir);
        let health = Arc::new(Health {
            dyncfg: Arc::downgrade(&daemon.dyncfg),
            calls: Mutex::default(),
        });
        assert!(daemon.dyncfg.add(&declaration, health.clone()));
        if restarted {
            let calls = health.calls.lock().unwrap().clone();
            assert!(calls.contains(&(Action::Add, true)), "{calls:?}");
            daemon.dyncfg.remove(declaration.id);
            assert!(!daemon.dyncfg.exists(declaration.id));
        } else {
            assert_eq!(daemon.admin("add", declaration.id, "cpu", "{}").await, 200);
            let calls = health.calls.lock().unwrap().clone();
            assert!(calls.contains(&(Action::Add, false)), "{calls:?}");
        }
    }
}

#[tokio::test]
async fn a_schema_file_of_the_user_wins() {
    let dir = TempDir::new().unwrap();
    for (tree, schema) in [("stock", "{\"stock\":1}"), ("etc", "{\"user\":1}")] {
        let schemas = dir.path().join(tree).join("schema.d");
        fs::create_dir_all(&schemas).unwrap();
        fs::write(schemas.join("test%3Asingle.json"), schema).unwrap();
    }
    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    plugin.calls();
    let reply = daemon.user(ADMIN, "schema", "test:single", "", "").await;
    assert_eq!(&*reply.body, br#"{"user":1}"#);
    assert!(plugin.calls().is_empty());
}

/// A file that tells nothing still claims its name: what the user saved in it is unknown, not absent.
#[tokio::test]
async fn an_unusable_file_keeps_the_job_waiting() {
    // the payload is too big, so only the id can be taken from this one
    let mut oversized = b"version=1\nid=test:single\nuser_disabled=true\n---\n".to_vec();
    oversized.resize(oversized.len() + 20 * 1024 * 1024 + 1, b'x');
    let cases: [(&str, &str, Option<&[u8]>); 6] = [
        ("empty", "test%3Asingle.dyncfg", Some(b"")),
        ("under the id itself", "test:single.dyncfg", Some(b"")),
        ("a directory", "test%3Asingle.dyncfg", None),
        ("too big a payload", "older.dyncfg", Some(&oversized)),
        (
            "a replaced id",
            "older.dyncfg",
            Some(b"id=test:single\nid=test:other\nuser_disabled=true\n"),
        ),
        // the last: a file larger than any that is read
        ("too big a file", "test%3Asingle.dyncfg", Some(b"")),
    ];
    for (case, name, content) in cases {
        let dir = TempDir::new().unwrap();
        // a `:` in a name is not the file's on Windows, but a stream of another file
        let path = dir
            .path()
            .join("lib/config")
            .join(&*nd_files::name_on_disk(name));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        match content {
            Some(content) => fs::write(&path, content).unwrap(),
            None => fs::create_dir(&path).unwrap(),
        }
        if case == "too big a file" {
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_len(21 * 1024 * 1024).unwrap();
        }

        let daemon = start(&dir);
        let plugin = Plugin::new();
        plugin.answer(|_| Some(422));
        assert!(daemon.line(&plugin, &format!("{SINGLE} restore-v1 g1 request")));
        let calls = plugin.calls();
        assert!(
            matches!(calls.as_slice(), [c] if c.ends_with(" unknown blocked")),
            "{case}: {calls:?}"
        );
    }
}

#[tokio::test]
async fn an_unusable_template_file_blocks_its_jobs() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("test%3Atmpl.dyncfg"), "").unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    plugin.answer(|_| Some(422));
    assert!(daemon.line(&plugin, &format!("{TEMPLATE} restore-v1 g1 template")));
    assert!(daemon.line(
        &plugin,
        "CONFIG test:tmpl:j1 create accepted job /collectors/test stock 'src' \
         'schema enable disable' 0x0 0x0 restore-v1 g2 request"
    ));
    let calls = plugin.calls();
    assert!(
        matches!(calls.as_slice(), [c] if c.ends_with(" unknown blocked")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_job_over_an_unusable_file_is_not_added() {
    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("test%3Atmpl%3Aj1.dyncfg"), "").unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, TEMPLATE));
    plugin.calls();
    let reply = daemon.user(ADMIN, "add", "test:tmpl", "j1", "{}").await;
    assert_eq!(reply.status, 503);
    assert!(String::from_utf8_lossy(&reply.body).contains("repair the saved configuration"));
    assert!(plugin.calls().is_empty());
}

/// The temporary file is made next to the target of a link, which may be on another file system.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_file_is_replaced_from_its_own_directory() {
    use std::time::SystemTime;

    let dir = TempDir::new().unwrap();
    let config = dir.path().join("lib/config");
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let target = elsewhere.join("single");
    fs::write(&target, "version=1\nid=test:single\nuser_disabled=false\n").unwrap();
    let link = config.join("test%3Asingle.dyncfg");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let daemon = start(&dir);
    let plugin = Plugin::new();
    assert!(daemon.line(&plugin, SINGLE));
    let untouched = SystemTime::UNIX_EPOCH;
    fs::File::open(&config)
        .unwrap()
        .set_modified(untouched)
        .unwrap();

    assert_eq!(daemon.admin("disable", "test:single", "", "").await, 200);
    assert_eq!(
        fs::metadata(&config).unwrap().modified().unwrap(),
        untouched
    );
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(
        fs::read_to_string(&target)
            .unwrap()
            .contains("user_disabled=true")
    );
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
}

/// Fails instead of hanging when `f` never returns.
fn returns(f: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        f();
        let _ = done.send(());
    });
    finished
        .recv_timeout(Duration::from_secs(10))
        .expect("deadlock");
}

/// Hooks of a host that ask dynamic configuration, and once take the configuration away again.
#[derive(Clone, Default)]
struct Hooks(Arc<OnceLock<Weak<DynCfg>>>);

impl HostHooks for Hooks {
    fn changed(&self, _manifest: bool) {
        if let Some(dyncfg) = self.0.get().and_then(Weak::upgrade)
            && dyncfg.exists("health:alert:prototype")
        {
            dyncfg.remove("health:alert:prototype");
        }
    }
}

/// A handler that asks dynamic configuration when it is dropped.
struct Dropped(Weak<DynCfg>);

impl Configurable for Dropped {
    fn handle(&self, _request: &Request<'_>) -> Reply {
        message(200, "")
    }
}

impl Drop for Dropped {
    fn drop(&mut self) {
        if let Some(dyncfg) = self.0.upgrade() {
            dyncfg.exists("health:alert:prototype");
        }
    }
}

fn prototype(id: &'static str) -> Declaration<'static> {
    Declaration {
        id,
        path: "/health/alerts/prototypes",
        status: Status::Accepted,
        config_type: ConfigType::Template,
        source_type: SourceType::Internal,
        source: "internal",
        cmds: Cmds(Cmds::ADD.0 | Cmds::SCHEMA.0),
        view_access: Access(0),
        edit_access: Access(0),
    }
}

#[tokio::test]
async fn hooks_may_call_back_and_see_the_changes_in_order() {
    let dir = TempDir::new().unwrap();
    let hooks = Hooks::default();
    let daemon = start_with(&dir, hooks.clone(), || {});
    hooks.0.set(Arc::downgrade(&daemon.dyncfg)).unwrap();
    let dyncfg = daemon.dyncfg.clone();
    returns(move || {
        let handler = Arc::new(Dropped(Weak::new()));
        assert!(dyncfg.add(&prototype("health:alert:prototype"), handler));
    });
    // registered, then removed by the hook: the other way round would leave the Function
    assert!(!daemon.dyncfg.exists("health:alert:prototype"));
    assert!(!daemon.host.available("config health:alert:prototype"));
}

#[tokio::test]
async fn a_handler_may_call_back_when_it_is_dropped() {
    let dir = TempDir::new().unwrap();
    let daemon = start(&dir);
    let dyncfg = daemon.dyncfg.clone();
    returns(move || {
        let handler = || Arc::new(Dropped(Arc::downgrade(&dyncfg)));
        let id = "health:alert:prototype";
        // replaced by another, removed, and refused
        assert!(dyncfg.add(&prototype(id), handler()));
        assert!(dyncfg.add(&prototype(id), handler()));
        dyncfg.remove(id);
        assert!(!dyncfg.add(&prototype("not valid"), handler()));
    });
}

#[test]
fn the_agent_may_call_back() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = TempDir::new().unwrap();
    let status = runtime.block_on(async {
        let cell = Hooks::default();
        let seen = cell.clone();
        let daemon = start_with(&dir, (), move || {
            if let Some(dyncfg) = seen.0.get().and_then(Weak::upgrade) {
                dyncfg.exists("test:single");
            }
        });
        cell.0.set(Arc::downgrade(&daemon.dyncfg)).unwrap();
        daemon.user(ADMIN, "tree", "", "", "").await.status
    });
    // a thread that hangs must not hang the test
    runtime.shutdown_background();
    assert_eq!(status, 200);
}
