// SPDX-License-Identifier: GPL-3.0-or-later
//! The table of [`crate::registration`]: each stage of a job of the restore protocol, against each thing that can
//! happen to it.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::ops::AddAssign as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nd_functions::{Access, Invocation, Provider, Responder};
use nd_plugin_proto as proto;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::daemon;
use crate::DynCfg;
use crate::daemon::message;
use crate::node::Protocol;
use crate::service::lock;

const JOB: &str = "test:tmpl:j";
const TEMPLATE: &str = "CONFIG test:tmpl create accepted template /collectors/test internal 'src' \
                        'add enable disable restart' 0x0 0x0 restore-v1";
const CMDS: &str = "'get update enable disable restart remove' 0x0 0x0 restore-v1";

/// Keeps what it is asked, until the test answers.
#[derive(Default)]
struct Plugin(Mutex<VecDeque<(String, Responder)>>);

impl Provider for Plugin {
    fn start(&self, call: Invocation, responder: Responder) {
        lock(&self.0).push_back((call.command, responder));
    }
}

struct Rig {
    _dir: TempDir,
    dyncfg: Arc<DynCfg>,
    plugin: Arc<Plugin>,
    answers: Arc<Mutex<Vec<u16>>>,
    /// What was sent and is not answered.
    open: VecDeque<(String, Responder)>,
}

impl Rig {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let (_, _, dyncfg) = daemon(&dir);
        lock(&dyncfg.state).writer.by_hand();
        lock(&dyncfg.state).clock = Some(Instant::now());
        let rig = Self {
            _dir: dir,
            dyncfg,
            plugin: Arc::default(),
            answers: Arc::default(),
            open: VecDeque::new(),
        };
        rig.line(&format!("{TEMPLATE} g1 template"));
        rig
    }

    fn line(&self, text: &str) {
        let connection: Arc<dyn Provider> = self.plugin.clone();
        let mut parser = proto::Parser::new(proto::Repertoire::Plugins);
        let event = parser.parse(text.as_bytes());
        let Ok(Some(proto::Event::Command(proto::Command::Config(c)))) = event else {
            panic!("not a CONFIG line: {event:?}");
        };
        assert!(self.dyncfg.config(&c, &connection));
        self.write();
    }

    fn write(&self) {
        loop {
            let step = lock(&self.dyncfg.state).writer.step();
            let Some(step) = step else { return };
            step(true);
        }
    }

    fn user(&self, id: &str, verb: &str) {
        let payload = matches!(verb.split(' ').next(), Some("add" | "update"));
        let answers = self.answers.clone();
        let call = Invocation {
            transaction: uuid::Uuid::new_v4(),
            command: format!("config {id} {verb}"),
            access: Access(0x7ff),
            source: "user=tester".to_string(),
            payload: payload.then(|| b"{}".as_slice().into()),
            timeout_s: 30,
            cancelled: CancellationToken::new(),
        };
        let responder =
            Responder::new(move |reply| lock(&answers).push(reply.map_or(0, |r| r.status)));
        let listed = lock(&self.dyncfg.state).nodes[id].listed;
        self.dyncfg.clone().run(call, responder, !listed);
        self.write();
    }

    /// Takes what was sent, in words without the numbers of the revisions.
    fn sent(&mut self) -> String {
        let calls = std::mem::take(&mut *lock(&self.plugin.0));
        let mut text = String::new();
        for (command, responder) in calls {
            let words = command
                .split(' ')
                .skip(2)
                .filter(|w| w.parse::<u64>().is_err());
            let words = words.filter(|w| *w != "restore-v1");
            let named = words.map(|w| if is_reserved(w) { "new" } else { w });
            let sep = if text.is_empty() { "" } else { ", " };
            let _ = write!(text, "{sep}{}", named.collect::<Vec<_>>().join(" "));
            self.open.push_back((command, responder));
        }
        text
    }

    fn answer(&mut self, code: u16) {
        self.sent();
        let (_, responder) = self.open.pop_front().unwrap();
        responder.respond(message(code, ""));
        self.write();
    }

    fn generation(&self) -> String {
        let state = lock(&self.dyncfg.state);
        let r = state.nodes[JOB].registration();
        r.map_or_else(String::new, |r| r.generation.clone())
    }

    /// The state of the job, in one word or two.
    fn is_at(&self) -> String {
        let state = lock(&self.dyncfg.state);
        let Some(node) = state.nodes.get(JOB) else {
            return "gone".to_string();
        };
        let mut text = match &node.protocol {
            Protocol::Plain => "Plain".to_string(),
            Protocol::Withdrawn => "Withdrawn".to_string(),
            Protocol::Restore(r) => format!("{:?} {:?}", r.stage, r.route),
        };
        if node.registration().is_some_and(|r| r.policy_pending) {
            text.push_str(" policy");
        }
        text
    }

    fn create(&self, source: &str, generation: &str, role: &str) {
        self.line(&format!(
            "CONFIG {JOB} create running job /collectors/test {source} 'src' {CMDS} {generation} {role}"
        ));
    }

    /// Brings a new job to `stage`.
    fn bring_to(&mut self, stage: &str) {
        match stage {
            "Adding" => self.user("test:tmpl", "add j"),
            "Offered" => {
                self.saved();
                self.line(&format!("{TEMPLATE} g3 template"));
            }
            "Removed" => {
                self.saved();
                self.user(JOB, "remove");
                self.line(&format!(
                    "CONFIG {JOB} delete restore-v1 {}",
                    self.generation()
                ));
                self.answer(503);
            }
            _ => {
                self.create("stock", "g2", "request");
                match stage {
                    "Pending" => {}
                    "Uncertain" => self.answer(503),
                    "Blocked" => self.answer(422),
                    _ => self.answer(202),
                }
                if stage == "Policy" {
                    self.user("test:tmpl", "disable");
                }
                if stage == "Hidden" {
                    self.line(&format!("CONFIG {JOB} delete restore-v1 g2 unlist"));
                }
            }
        }
        self.sent();
        lock(&self.answers).clear();
    }

    /// A job that a user has added, and that runs.
    fn saved(&mut self) {
        self.user("test:tmpl", "add j");
        self.answer(202);
        self.sent();
        let generation = self.generation();
        self.create("dyncfg", &generation, "added");
        self.answer(202);
        assert_eq!(self.is_at(), "Adopted Published");
    }

    /// `false` when this cannot happen now.
    fn happens(&mut self, event: &str) -> bool {
        let generation = self.generation();
        let has_open = !self.open.is_empty();
        match event {
            "template" => self.line(&format!("{TEMPLATE} g9 template")),
            "request" => self.create("stock", "g8", "request"),
            "added" => self.create("dyncfg", &generation, "added"),
            "publish" => self.create("stock", &generation, "publish"),
            "relist" => self.create("stock", "g7", "publish"),
            "unlist" => self.line(&format!(
                "CONFIG {JOB} delete restore-v1 {generation} unlist"
            )),
            "delete" => self.line(&format!("CONFIG {JOB} delete restore-v1 {generation}")),
            "late" => {
                lock(&self.dyncfg.state)
                    .clock
                    .as_mut()
                    .unwrap()
                    .add_assign(Duration::from_secs(31));
                lock(&self.dyncfg.state).is_busy(JOB);
            }
            "policy" => self.user("test:tmpl", "disable"),
            "202" | "422" | "503" => {
                if has_open {
                    self.answer(event.parse().unwrap());
                }
                return has_open;
            }
            verb => self.user(JOB, verb),
        }
        true
    }
}

/// `s12` and `a7`, which the daemon makes from revisions.
fn is_reserved(word: &str) -> bool {
    let digits = word.strip_prefix(['s', 'a']);
    digits.is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
}

const STAGES: [&str; 9] = [
    "Adding",
    "Offered",
    "Pending",
    "Uncertain",
    "Adopted",
    "Policy",
    "Blocked",
    "Hidden",
    "Removed",
];
const EVENTS: [&str; 17] = [
    "template", "request", "added", "publish", "relist", "unlist", "delete", "202", "422", "503",
    "late", "policy", "disable", "enable", "update", "restart", "remove",
];

#[tokio::test]
async fn each_event_at_each_stage() {
    let mut table = String::new();
    for stage in STAGES {
        let _ = writeln!(table, "{stage}");
        for event in EVENTS {
            let mut rig = Rig::new();
            rig.bring_to(stage);
            let before = rig.is_at();
            if !rig.happens(event) {
                continue;
            }
            let sent = rig.sent();
            let answers = lock(&rig.answers).clone();
            let now = rig.is_at();
            if now == before && sent.is_empty() && answers.is_empty() {
                continue;
            }
            let _ = write!(table, "  {event}: {now}");
            if !sent.is_empty() {
                let _ = write!(table, "; {sent}");
            }
            if let Some(code) = answers.first() {
                let _ = write!(table, "; {code}");
            }
            table.push('\n');
        }
    }
    assert_eq!(table, include_str!("table.txt"), "{table}");
}

/// A decision that was repeated has two answers on their way, for the same revision: only the last one counts.
#[tokio::test]
async fn the_late_answer_to_a_repeated_decision_says_nothing() {
    let mut rig = Rig::new();
    rig.bring_to("Pending");
    rig.happens("late");
    rig.happens("restart");
    assert_eq!(rig.sent(), "restore g2 enabled file");
    rig.answer(422);
    assert_eq!(rig.is_at(), "Pending Published");
    rig.answer(202);
    assert_eq!(rig.is_at(), "Adopted Published");
}
