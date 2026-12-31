// SPDX-License-Identifier: GPL-3.0-or-later
//! Who asks the Agent in a scenario: users, scripts and assistants.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use netdata_agent::clock as agent_clock;
use netdata_agent::play::{self, Answer, Question};

use super::nodes::Nodes;
use super::spawn;
use super::step::Step;
use crate::entry::clock;
use crate::{others, trace};

const THREADS: usize = 4;
/// Each thread begins so many questions after the one before, so that different ones meet.
const APART: usize = 7;

/// Asks the question of a step.
fn ask(step: &Step, is_client_there: &dyn Fn() -> bool) -> Answer {
    let (token, rights) = (step.text("token"), step.text("rights"));
    let question = Question {
        path: &step.text_or("path", c""),
        query: &step.text_or("query", c""),
        // with its length: a request may have a zero byte
        payload: step.bytes("payload"),
        token: token.as_deref(),
        // "anonymous": who is not signed in; "none": the same when the Agent is protected with tokens
        has_all_rights: rights.is_none(),
        is_protected: rights.as_deref() == Some(c"none"),
    };
    play::ask(&question, is_client_there)
}

/// Each look at the clock takes `slow_ms` during the work.
fn with_slow_clock(step: &Step, work: impl FnOnce() -> Answer) -> Answer {
    let begin_us = agent_clock::monotonic_us();
    play::set_step_of_clock(1 + step.integer("slow_ms", 0) as u64 * 1000);
    let answer = work();
    play::set_step_of_clock(1);
    if step.member("slow_ms").is_some() {
        play::set_clocks(agent_clock::time_of_day_us(), begin_us);
    }
    answer
}

pub(super) fn get(step: &Step, nodes: &Nodes) {
    // the client goes at the look with this number; 0 for never
    let gone = step.integer("gone", 0);
    // how often somebody looked, and the most nodes that nobody could remove during a look
    let (looks, held) = (Cell::new(0_i64), Cell::new(0_i64));
    let is_client_there = || {
        if gone == 0 {
            return true;
        }
        let pinned = nodes.each().filter(|(_, host)| host.is_pinned()).count();
        held.set(held.get().max(pinned as i64));
        looks.set(looks.get() + 1);
        looks.get() < gone
    };
    let answer = with_slow_clock(step, || ask(step, &is_client_there));

    trace::tell("get", |record| {
        record.integer("now", clock());
        record.text("path", step.text_or("path", c"").to_bytes());
        record.text("query", step.text_or("query", c"").to_bytes());
        record.integer("code", answer.code);
        record.text("type", &answer.content_type);
        // else the web server decides
        if answer.expires != 0 {
            record.integer("expires_in", answer.expires - clock());
        }
        if answer.is_not_cacheable {
            record.integer("no_cache", 1);
        }
        if !answer.header.is_empty() {
            record.text("header", &answer.header);
        }
        record.text("answer", &answer.text);
        if gone != 0 {
            record.integer("looks", looks.get());
            record.integer("held", held.get());
        }
    });
}

/// A tool of the MCP server. The step has the members `name` and `arguments` of such a request.
pub(super) fn call_tool(step: &Step) {
    let call = crate::entry::terminated(&step.whole_json());
    let answer = with_slow_clock(step, || play::call_tool(&call));
    trace::tell("tool", |record| {
        record.integer("now", clock());
        record.text("name", step.text_or("name", c"").to_bytes());
        record.text("arguments", step.json("arguments").unwrap_or_default());
        record.integer("code", answer.code);
        record.text("error", &answer.error);
        record.text("answer", &answer.text);
    });
}

/// A user silences alerts, with the query of an API call to `/api/v1/manage/health`.
pub(super) fn silence(step: &Step) {
    let query = step.text_or("query", c"");
    let answer = play::ask(
        &Question {
            path: c"/api/v1/manage/health",
            query: &query,
            payload: None,
            token: Some(c"health-trace"),
            has_all_rights: true,
            is_protected: false,
        },
        &|| true,
    );
    if answer.code != 200 {
        step.fail("the API for silencers refused the query");
    }
    trace::tell("silence", |record| record.text("query", query.to_bytes()));
}

thread_local! {
    /// The last step `when_changed`. Not in the player: that is busy with the request that changes the alert.
    static WHEN_CHANGED: RefCell<Option<Step>> = const { RefCell::new(None) };
}

pub(super) fn ask_when_changed(step: &Step) {
    WHEN_CHANGED.set(Some(step.clone()));
}

/// An alert gets other rules, or one of `alerts.d` is switched, and it is decided already whether it will be on: does what waits for
/// that.
pub fn before_change(alert: &[u8]) {
    let is_for = |step: &mut Step| step.text_or("alert", c"").to_bytes() == alert;
    let step = WHEN_CHANGED.with_borrow_mut(|step| step.take_if(is_for));
    for question in step.iter().flat_map(|step| step.steps("questions")) {
        let answer = ask(&question, &|| true);
        if answer.code != 200 {
            question.fail(format_args!("the answer has the code {}", answer.code));
        }
    }
    if step.is_some_and(|step| step.is("run"))
        && let Some(others) = others::get()
    {
        others.tick();
    }
}

/// Threads that ask the API while the next steps are played. Nobody looks at the answers.
#[derive(Default)]
pub(super) struct Askers {
    threads: Vec<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl Askers {
    pub(super) fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            thread.join().expect("a thread that asks");
        }
    }

    /// Ends the last ones, and starts others if the step has questions.
    pub(super) fn play(&mut self, step: &Step) {
        self.stop();
        let questions: Arc<[Step]> = step.steps("questions").into();
        if questions.is_empty() {
            return;
        }
        self.stop = Arc::default();
        self.threads.extend((0..THREADS).map(|number| {
            let (questions, stop) = (questions.clone(), self.stop.clone());
            spawn(move || {
                let questions = questions.iter().cycle().skip(number * APART);
                for question in questions.take_while(|_| !stop.load(Ordering::Acquire)) {
                    ask(question, &|| true);
                    // each question moves the clock a little: not so often that it comes to the next second
                    thread::sleep(Duration::from_micros(500));
                }
            })
        }));
    }
}
