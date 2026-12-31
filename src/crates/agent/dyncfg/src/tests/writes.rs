// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens to a configuration while the file of an earlier command waits for the disk.

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nd_functions::{
    Access, Functions, HostFunctions, Invocation, Provider, Reply, Request, Responder,
};
use nd_plugin_proto as proto;
use tempfile::TempDir;
use tokio::task::JoinHandle;

use super::daemon;
use crate::service::lock;
use crate::{Configurable, DynCfg, Status, message};

const SINGLE: &str = "CONFIG test:single create running single /collectors/test stock 'src' \
                      'get update enable disable restart' 0x0 0x0";
const TEMPLATE: &str = "CONFIG test:tmpl create accepted template /collectors/test internal 'src' \
                        'add enable disable restart' 0x0 0x0";
const STOCK_JOB: &str = "CONFIG test:tmpl:j create running job /collectors/test stock 'src' \
                         'get update enable disable restart' 0x0 0x0";
const JOB: &str = "test:tmpl:j";

type Rule = Box<dyn Fn(&str) -> Option<u16> + Send>;

/// A connection of a plugin that answers at once, by a rule.
struct Plugin {
    calls: Mutex<Vec<(String, String)>>,
    rule: Mutex<Rule>,
    open: Mutex<Vec<Responder>>,
}

impl Plugin {
    fn new() -> Arc<Self> {
        Self::with(|_| Some(200))
    }

    fn with(rule: impl Fn(&str) -> Option<u16> + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            rule: Mutex::new(Box::new(rule)),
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
        let code = (lock(&self.rule))(&call.command);
        match code {
            Some(code) => responder.respond(message(code, "from plugin")),
            None => lock(&self.open).push(responder),
        }
    }
}

struct Rig {
    dir: TempDir,
    functions: Arc<Functions>,
    host: Arc<HostFunctions>,
    dyncfg: Arc<DynCfg>,
}

impl Rig {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let (functions, host, dyncfg) = daemon(&dir);
        Self {
            dir,
            functions,
            host,
            dyncfg,
        }
    }

    fn line(&self, plugin: &Arc<Plugin>, text: &str) {
        let connection: Arc<dyn Provider> = plugin.clone();
        let mut parser = proto::Parser::new(proto::Repertoire::Plugins);
        let event = parser.parse(text.as_bytes());
        let Ok(Some(proto::Event::Command(proto::Command::Config(c)))) = event else {
            panic!("not a CONFIG line: {event:?}");
        };
        assert!(self.dyncfg.config(&c, &connection));
    }

    /// What waits: for the disk, for the command before it, for a plugin.
    fn waiting(&self) -> (usize, usize) {
        let state = lock(&self.dyncfg.state);
        let turns: usize = state.writing.values().map(VecDeque::len).sum();
        let writes = state.writer.left() + state.writing.len() + turns;
        drop(state);
        (writes, lock(&self.dyncfg.in_flight).len())
    }

    /// Sends a user's command, and returns when it is answered or waits for something.
    async fn send(&self, command: &str, payload: Option<&str>) -> JoinHandle<Reply> {
        let (functions, host) = (self.functions.clone(), self.host.clone());
        let (command, payload) = (command.to_string(), payload.map(|p| p.as_bytes().to_vec()));
        let before = self.waiting();
        let call = tokio::spawn(async move {
            let request = Request {
                command: command.as_bytes(),
                access: Access(0x7ff),
                timeout_s: 10,
                payload,
                ..Request::default()
            };
            functions.call(&host, request, &()).await
        });
        // a plugin that answers at once has the call for a moment only
        let mut asked = 0;
        for _ in 0..2000 {
            let now = self.waiting();
            asked = if now.1 > before.1 { asked + 1 } else { 0 };
            if call.is_finished() || now.0 > before.0 || asked > 5 {
                return call;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the command neither ends nor waits")
    }

    async fn ask(&self, command: &str, payload: Option<&str>) -> u16 {
        self.send(command, payload).await.await.unwrap().status
    }

    /// The writer waits here until it is let go.
    fn hang(&self) -> std::sync::mpsc::Sender<()> {
        let (release, still) = lock(&self.dyncfg.state).writer.hang();
        // a change that is just done still counts for a moment, and `send` would then not see that the next one waits.
        // The second hang of a test does not get there before the first is let go
        let _ = still.recv_timeout(Duration::from_millis(200));
        release
    }

    fn config_dir(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    fn break_disk(&self) {
        fs::rename(self.config_dir(), self.dir.path().join("away")).unwrap();
    }

    fn mend_disk(&self) {
        fs::rename(self.dir.path().join("away"), self.config_dir()).unwrap();
    }

    fn file(&self, id: &str) -> Option<String> {
        let name = format!("{}.dyncfg", id.replace(':', "%3A"));
        fs::read_to_string(self.config_dir().join(name)).ok()
    }

    fn is_registered(&self, id: &str) -> bool {
        self.host.available(&format!("config {id}"))
    }
}

async fn settled() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

/// A daemon that stops waits for what a slow disk has not taken yet, but not for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_waits_for_the_writes() {
    let rig = Rig::new();
    assert_eq!(rig.dyncfg.wait_for_writes(Duration::ZERO), 0);
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let hold = rig.hang();
    let update = rig.send("config test:single update", Some("{}")).await;
    // the one that hangs, and the one behind it
    assert_eq!(rig.dyncfg.wait_for_writes(Duration::from_millis(20)), 2);

    let dyncfg = rig.dyncfg.clone();
    let stop = tokio::task::spawn_blocking(move || dyncfg.wait_for_writes(Duration::from_secs(10)));
    settled().await;
    assert!(!stop.is_finished());
    hold.send(()).unwrap();
    assert_eq!(stop.await.unwrap(), 0);
    assert!(rig.file("test:single").is_some());
    assert_eq!(update.await.unwrap().status, 200);
}

/// The first of two commands on one id cannot be saved: the file of the second must not say that it was.
#[tokio::test]
async fn a_change_that_was_refused_is_not_saved_by_the_next() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let first = rig.hang();
    let disable = rig.send("config test:single disable", None).await;
    let second = rig.hang();
    let update = rig.send("config test:single update", Some("{}")).await;
    rig.break_disk();
    first.send(()).unwrap();
    assert_eq!(disable.await.unwrap().status, 500);
    rig.mend_disk();
    second.send(()).unwrap();
    assert_eq!(update.await.unwrap().status, 200);
    let file = rig.file("test:single").unwrap();
    assert!(file.contains("user_disabled=false"), "{file}");
    assert!(!rig.dyncfg.is_user_disabled("test:single"));
}

/// Neither of two commands can be saved: nothing of either stays.
#[tokio::test]
async fn two_changes_that_were_refused_leave_nothing() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let hold = rig.hang();
    let disable = rig.send("config test:single disable", None).await;
    let update = rig.send("config test:single update", Some("{}")).await;
    rig.break_disk();
    hold.send(()).unwrap();
    assert_eq!(disable.await.unwrap().status, 500);
    assert_eq!(update.await.unwrap().status, 500);
    assert!(!rig.dyncfg.is_user_disabled("test:single"));
    let state = lock(&rig.dyncfg.state);
    assert_eq!(state.nodes["test:single"].saved.saves, 0);
    assert!(!state.files.is_present("test:single"));
}

/// A job that appears while the policy of its template waits follows what was saved in the end.
#[tokio::test]
async fn a_job_does_not_follow_a_policy_that_was_refused() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, TEMPLATE);
    let hold = rig.hang();
    let disable = rig.send("config test:tmpl disable", None).await;
    rig.line(&plugin, STOCK_JOB);
    rig.break_disk();
    hold.send(()).unwrap();
    assert_eq!(disable.await.unwrap().status, 500);
    assert_eq!(plugin.calls().last().unwrap(), "config test:tmpl:j enable");
}

#[tokio::test]
async fn a_job_follows_a_policy_that_was_saved_after_it_appeared() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, TEMPLATE);
    let hold = rig.hang();
    let disable = rig.send("config test:tmpl disable", None).await;
    rig.line(&plugin, STOCK_JOB);
    let enable = rig.send("config test:tmpl enable", None).await;
    let last = rig.send("config test:tmpl disable", None).await;
    hold.send(()).unwrap();
    for call in [disable, enable, last] {
        assert_eq!(call.await.unwrap().status, 200);
    }
    assert_eq!(plugin.calls().last().unwrap(), "config test:tmpl:j disable");
    assert!(
        rig.file("test:tmpl")
            .unwrap()
            .contains("user_disabled=true")
    );
}

/// What takes the place of a removed job is not removed with it.
#[tokio::test]
async fn a_job_registered_while_another_of_its_name_is_removed_stays() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, TEMPLATE);
    assert_eq!(rig.ask("config test:tmpl add j", Some("{}")).await, 200);
    rig.line(&plugin, &STOCK_JOB.replace("stock", "dyncfg"));
    let hold = rig.hang();
    let remove = rig.send(&format!("config {JOB} remove"), None).await;
    rig.line(&plugin, &format!("CONFIG {JOB} delete"));
    rig.line(&plugin, STOCK_JOB);
    hold.send(()).unwrap();
    assert_eq!(remove.await.unwrap().status, 200);
    assert!(rig.dyncfg.exists(JOB) && rig.is_registered(JOB));
    assert_eq!(rig.file(JOB), None);
}

/// The plugin starts again while the file of a removed job waits: it must not get the job back.
#[tokio::test]
async fn a_removed_job_is_not_given_to_the_next_plugin() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, TEMPLATE);
    assert_eq!(rig.ask("config test:tmpl add j", Some("{}")).await, 200);
    rig.line(&plugin, &STOCK_JOB.replace("stock", "dyncfg"));
    let hold = rig.hang();
    let remove = rig.send(&format!("config {JOB} remove"), None).await;
    let next = Plugin::new();
    rig.line(&next, TEMPLATE);
    hold.send(()).unwrap();
    assert_eq!(remove.await.unwrap().status, 200);
    assert_eq!(next.calls(), Vec::<String>::new());
    assert!(!rig.dyncfg.exists(JOB));
}

#[tokio::test]
async fn a_removed_orphan_is_not_given_to_a_plugin() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, TEMPLATE);
    assert_eq!(rig.ask("config test:tmpl add j", Some("{}")).await, 200);
    // no plugin has registered it, so it is an orphan
    let hold = rig.hang();
    let remove = rig.send(&format!("config {JOB} remove"), None).await;
    let next = Plugin::new();
    rig.line(&next, TEMPLATE);
    hold.send(()).unwrap();
    assert_eq!(remove.await.unwrap().status, 200);
    assert_eq!(next.calls(), Vec::<String>::new());
    assert!(!rig.dyncfg.exists(JOB));
}

/// The file could not be removed, so the job is still the user's, and the plugin that came meanwhile gets it.
#[tokio::test]
async fn a_job_that_could_not_be_removed_is_given_to_the_next_plugin() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, TEMPLATE);
    assert_eq!(rig.ask("config test:tmpl add j", Some("{}")).await, 200);
    rig.line(&plugin, &STOCK_JOB.replace("stock", "dyncfg"));
    let hold = rig.hang();
    let remove = rig.send(&format!("config {JOB} remove"), None).await;
    let next = Plugin::new();
    rig.line(&next, TEMPLATE);
    // a directory cannot be removed as a file
    let path = rig.config_dir().join("test%3Atmpl%3Aj.dyncfg");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    hold.send(()).unwrap();
    assert_eq!(remove.await.unwrap().status, 500);
    assert_eq!(next.calls(), ["config test:tmpl add j"]);
    let state = lock(&rig.dyncfg.state);
    assert_eq!(state.nodes[JOB].saved.saves, 1);
}

/// Nothing is left of a job that its plugin took back while its file could not be written.
#[tokio::test]
async fn a_configuration_taken_back_during_a_failed_write_is_gone() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let hold = rig.hang();
    let disable = rig.send("config test:single disable", None).await;
    rig.line(&plugin, "CONFIG test:single delete");
    rig.break_disk();
    hold.send(()).unwrap();
    assert_eq!(disable.await.unwrap().status, 500);
    assert!(!rig.dyncfg.exists("test:single"));
}

/// The template starts again while an added job is saved: the job gets the saved settings, also when it is asked
/// again, and not "what you have already".
#[tokio::test]
async fn an_added_job_is_restored_by_the_next_plugin() {
    let rig = Rig::new();
    let plugin = Plugin::with(|_| Some(202));
    rig.line(&plugin, &format!("{TEMPLATE} restore-v1 g1 template"));
    let hold = rig.hang();
    let add = rig.send("config test:tmpl add j", Some("{}")).await;
    let next = Plugin::with(|_| Some(503));
    rig.line(&next, &format!("{TEMPLATE} restore-v1 g2 template"));
    let first = next.calls();
    assert!(
        matches!(&first[..], [c] if c.contains(" enabled saved j")),
        "{first:?}"
    );
    hold.send(()).unwrap();
    assert_eq!(add.await.unwrap().status, 202);
    // refused while the outcome is unknown, but the decision is repeated
    assert_eq!(rig.ask(&format!("config {JOB} restart"), None).await, 503);
    let again = next.calls();
    assert!(
        matches!(&again[..], [c] if c.contains(" enabled saved j")),
        "{again:?}"
    );
}

/// A plugin that starts again gets the settings of the first command; those of the second, which only the plugin
/// that is gone accepted, are not saved behind its back.
#[tokio::test]
async fn an_answer_of_a_plugin_that_was_replaced_is_not_saved_later() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let hold = rig.hang();
    let one = rig
        .send("config test:single update", Some("{\"n\":1}"))
        .await;
    let two = rig
        .send("config test:single update", Some("{\"n\":2}"))
        .await;
    let next = Plugin::new();
    rig.line(&next, SINGLE);
    let told = lock(&next.calls).last().unwrap().1.clone();
    hold.send(()).unwrap();
    let codes = (one.await.unwrap().status, two.await.unwrap().status);
    let file = rig.file("test:single").unwrap();
    assert!(
        file.ends_with(&told),
        "told {told}, {codes:?}, saved {file}"
    );
}

/// A handler of the daemon that panics when it is asked by the daemon itself.
struct Fragile;

impl Configurable for Fragile {
    fn handle(&self, request: &crate::Request<'_>) -> Reply {
        assert!(
            !request.saved || request.action == crate::Action::Enable,
            "for the test"
        );
        message(200, "")
    }
}

#[tokio::test]
async fn a_panic_after_a_write_holds_up_nobody() {
    let rig = Rig::new();
    let declaration = |id, kind, cmds| crate::Declaration {
        id,
        path: "/x",
        status: Status::Running,
        config_type: kind,
        source_type: crate::SourceType::Internal,
        source: "",
        cmds,
        view_access: Access(0),
        edit_access: Access(0),
    };
    let cmds = crate::Cmds(crate::Cmds::ENABLE.0 | crate::Cmds::ADD.0);
    let handler = Arc::new(Fragile);
    let (template, job) = (crate::ConfigType::Template, crate::ConfigType::Job);
    assert!(
        rig.dyncfg
            .add(&declaration("a:t", template, cmds), handler.clone())
    );
    assert!(rig.dyncfg.add(&declaration("a:t:j", job, cmds), handler));
    let hold = rig.hang();
    // applied to the job, whose handler panics
    let disable = rig.send("config a:t disable", None).await;
    let enable = rig.send("config a:t enable", None).await;
    hold.send(()).unwrap();
    disable.await.unwrap();
    assert_eq!(enable.await.unwrap().status, 200);
    assert!(rig.file("a:t").unwrap().contains("user_disabled=false"));
}

/// The daemon stops: what a plugin has accepted is still saved, in the time that the runtime gives its threads.
#[test]
fn a_write_that_waits_ends_before_the_runtime() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let rig = runtime.block_on(async {
        let rig = Rig::new();
        rig.line(&Plugin::new(), SINGLE);
        let hold = rig.hang();
        drop(rig.send("config test:single disable", None).await);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let _ = hold.send(());
        });
        rig
    });
    runtime.shutdown_timeout(Duration::from_secs(10));
    assert!(rig.file("test:single").is_some());
}

/// A line of the plugin that was replaced, read late, does not take a job of the new one.
#[tokio::test]
async fn a_plugin_that_was_replaced_registers_no_job() {
    let rig = Rig::new();
    let (old, new) = (Plugin::with(|_| Some(202)), Plugin::with(|_| Some(202)));
    rig.line(&old, &format!("{TEMPLATE} restore-v1 g1 template"));
    rig.line(&new, &format!("{TEMPLATE} restore-v1 g1 template"));
    rig.line(&old, &format!("{STOCK_JOB} restore-v1 g2 request"));
    assert!(!rig.dyncfg.exists(JOB) && old.calls().is_empty());
    rig.line(&new, &format!("{STOCK_JOB} restore-v1 g2 request"));
    assert_eq!(new.calls().len(), 1);
}

/// The plugin has removed the job, but its answer is lost: the user is told so, and can remove it again.
#[tokio::test]
async fn a_job_whose_removal_got_no_answer_can_be_removed() {
    let rig = Rig::new();
    let plugin = Plugin::with(|_| Some(202));
    rig.line(&plugin, &format!("{TEMPLATE} restore-v1 g1 template"));
    assert_eq!(rig.ask("config test:tmpl add j", Some("{}")).await, 202);
    let next = Plugin::with(|command| (!command.contains(" remove ")).then_some(202));
    rig.line(&next, &format!("{TEMPLATE} restore-v1 g2 template"));
    let call = next.calls().remove(0);
    let revision = call.split(' ').nth(4).unwrap().to_string();
    let job = STOCK_JOB.replace("stock", "dyncfg");
    rig.line(&next, &format!("{job} restore-v1 s{revision} publish"));
    let remove = rig.send(&format!("config {JOB} remove"), None).await;
    rig.line(
        &next,
        &format!("CONFIG {JOB} delete restore-v1 s{revision}"),
    );
    lock(&next.open).clear();
    assert_eq!(remove.await.unwrap().status, 503);
    assert_eq!(rig.ask(&format!("config {JOB} remove"), None).await, 200);
    assert!(!rig.dyncfg.exists(JOB) && rig.file(JOB).is_none());
}

/// The next plugin was offered an added job whose file could then not be written, and refused it.
#[tokio::test]
async fn an_offer_that_was_not_saved_can_be_removed() {
    let rig = Rig::new();
    let plugin = Plugin::with(|_| Some(202));
    rig.line(&plugin, &format!("{TEMPLATE} restore-v1 g1 template"));
    let hold = rig.hang();
    let add = rig.send("config test:tmpl add j", Some("{}")).await;
    let next = Plugin::with(|_| Some(503));
    rig.line(&next, &format!("{TEMPLATE} restore-v1 g2 template"));
    rig.break_disk();
    hold.send(()).unwrap();
    assert_eq!(add.await.unwrap().status, 500);
    rig.mend_disk();
    assert_eq!(rig.ask(&format!("config {JOB} remove"), None).await, 200);
    assert!(!rig.dyncfg.exists(JOB));
}

/// The same plugin registers it again between two commands whose files wait: it ends with the settings of the last.
#[tokio::test]
async fn settings_that_waited_reach_a_plugin_that_registered_again() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let hold = rig.hang();
    let one = rig
        .send("config test:single update", Some("{\"n\":1}"))
        .await;
    let two = rig
        .send("config test:single update", Some("{\"n\":2}"))
        .await;
    rig.line(&plugin, SINGLE);
    hold.send(()).unwrap();
    for call in [one, two] {
        assert_eq!(call.await.unwrap().status, 200);
    }
    settled().await;
    assert_eq!(lock(&plugin.calls).last().unwrap().1, "{\"n\":2}");
    assert!(rig.file("test:single").unwrap().ends_with("{\"n\":2}"));
}
