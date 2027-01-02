// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens to a configuration while the file of an earlier command waits for the disk.

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Duration;

use nd_base::lock;
use nd_functions::{Access, Functions, HostFunctions, Reply, Request};
use tempfile::TempDir;
use tokio::task::JoinHandle;

use super::{Plugin, daemon, feed};
use crate::{Cmds, Configurable, DynCfg, Status, message};

const SINGLE: &str = "CONFIG test:single create running single /collectors/test stock 'src' \
                      'get update enable disable restart' 0x0 0x0";
const TEMPLATE: &str = "CONFIG test:tmpl create accepted template /collectors/test internal 'src' \
                        'add enable disable restart' 0x0 0x0";
const STOCK_JOB: &str = "CONFIG test:tmpl:j create running job /collectors/test stock 'src' \
                         'get update enable disable restart' 0x0 0x0";
const JOB: &str = "test:tmpl:j";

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
        assert!(feed(&self.dyncfg, plugin.clone(), text));
    }

    /// The writes that are not done, and the commands that wait for one of them.
    fn writes(&self) -> usize {
        let state = lock(&self.dyncfg.state);
        let turns: usize = state.writing.values().map(VecDeque::len).sum();
        state.writer.left() + state.writing.len() + turns
    }

    fn call(&self, command: &str, payload: Option<&str>) -> JoinHandle<Reply> {
        let (functions, host) = (self.functions.clone(), self.host.clone());
        let (command, payload) = (command.to_string(), payload.map(|p| p.as_bytes().to_vec()));
        tokio::spawn(async move {
            let request = Request {
                command: command.as_bytes(),
                access: Access(0x7ff),
                timeout_s: 10,
                payload,
                ..Request::default()
            };
            functions.call(&host, request, &()).await
        })
    }

    /// Sends a user's command, and returns when it is answered or waits for the disk.
    async fn send(&self, command: &str, payload: Option<&str>) -> JoinHandle<Reply> {
        let before = self.writes();
        let call = self.call(command, payload);
        let what = "an answer, or a write that waits";
        nd_test::wait_until_async(what, || call.is_finished() || self.writes() > before).await;
        call
    }

    /// Sends a user's command that `plugin` keeps without an answer, and returns when it has it.
    async fn send_unanswered(&self, plugin: &Plugin, command: &str) -> JoinHandle<Reply> {
        let call = self.call(command, None);
        let what = "the plugin to have the command";
        nd_test::wait_until_async(what, || !lock(&plugin.open).is_empty()).await;
        call
    }

    async fn ask(&self, command: &str, payload: Option<&str>) -> u16 {
        self.send(command, payload).await.await.unwrap().status
    }

    /// The writer stands still until the sender is used or dropped. All that was before is done by then.
    fn hang(&self) -> Sender<()> {
        let (release, still) = lock(&self.dyncfg.state).writer.hang();
        still.recv_timeout(nd_test::LIMIT).expect("the writer");
        release
    }

    /// As [`Self::hang`], behind a write that waits already.
    fn hang_behind(&self) -> Sender<()> {
        lock(&self.dyncfg.state).writer.hang().0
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
    // a stop that does not wait may not be seen in this time, but one that waits never fails here
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!stop.is_finished());
    hold.send(()).unwrap();
    assert_eq!(stop.await.unwrap(), 0);
    assert!(rig.file("test:single").is_some());
    assert_eq!(update.await.unwrap().status, 200);
}

/// A disk that hangs holds up the answer that says "saved", and nothing else: not the plugin that is read, not a
/// question about a configuration.
#[tokio::test]
async fn a_disk_that_hangs_holds_up_only_what_it_saves() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let hold = rig.hang();
    // the one worker of this runtime is free while the command waits
    let disable = rig.send("config test:single disable", None).await;
    assert!(rig.dyncfg.is_user_disabled("test:single"));
    rig.line(&plugin, "CONFIG test:single status running");
    assert_eq!(rig.ask("config test:single get", None).await, 200);
    assert!(!disable.is_finished());
    assert_eq!(rig.file("test:single"), None);

    hold.send(()).unwrap();
    assert_eq!(disable.await.unwrap().status, 200);
    let file = rig.file("test:single").unwrap();
    assert!(file.contains("user_disabled=true"), "{file}");
}

/// The plugin registers the job it accepted while the file is written: what it says then is newer than its answer.
#[tokio::test]
async fn what_the_plugin_says_during_a_write_stands() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, TEMPLATE);
    let hold = rig.hang();
    // an id too long for a file name: the write fails
    let name = "n".repeat(300);
    let id = format!("test:tmpl:{name}");
    let add = rig
        .send(&format!("config test:tmpl add {name}"), Some("{}"))
        .await;
    let line = format!(
        "CONFIG {id} create running job /collectors/test dyncfg 'src' 'get restart' 0x0 0x0"
    );
    rig.line(&plugin, &line);
    hold.send(()).unwrap();
    assert_eq!(add.await.unwrap().status, 500);
    let state = lock(&rig.dyncfg.state);
    let job = &state.nodes[&id];
    assert_eq!(job.current.status, Status::Running);
    assert!(job.cmds.contains(Cmds::RESTART));
}

/// The first of two commands on one id cannot be saved: the file of the second must not say that it was.
#[tokio::test]
async fn a_change_that_was_refused_is_not_saved_by_the_next() {
    let rig = Rig::new();
    let plugin = Plugin::new();
    rig.line(&plugin, SINGLE);
    let first = rig.hang();
    let disable = rig.send("config test:single disable", None).await;
    let second = rig.hang_behind();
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
            // the stop has most likely begun then; if not, the test only misses a writer that nothing waits for
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(hold);
        });
        rig
    });
    runtime.shutdown_timeout(nd_test::LIMIT);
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
    let remove = rig
        .send_unanswered(&next, &format!("config {JOB} remove"))
        .await;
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
    assert_eq!(lock(&plugin.calls).last().unwrap().1, "{\"n\":2}");
    assert!(rig.file("test:single").unwrap().ends_with("{\"n\":2}"));
}
