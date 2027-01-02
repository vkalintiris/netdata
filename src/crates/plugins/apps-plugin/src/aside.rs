// SPDX-License-Identifier: GPL-3.0-or-later
//! Asks the system what it may never answer.
//!
//! Some questions about a process lead into memory or paths that its user chose, and these can be on a file system whose
//! server is gone. Others wait in the kernel until the process has started its program, which can be on such a file system
//! too. The kernel holds whoever asks, and nothing ends that.
//!
//! So a thread asks one question after the other. When it is silent for a moment, it is left to wait for that one answer,
//! and a new thread goes on behind it. At the end there is a last, short wait for all that are late. Who needs an answer
//! that did not come asks again in the next scan; nothing is asked while a thread still waits for it.
//!
//! The limit is only on silence: many processes on a slow machine may take their time.

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::Builder,
    time::{Duration, Instant},
};

/// How long we wait in the end for answers that are late. Any system that works is faster.
const PATIENCE: Duration = Duration::from_millis(250);
/// After this part of it another thread goes on.
const SILENCE: u32 = 10;
/// Threads that may wait at the same time, each for one answer. When there are so many, no more is asked behind them.
const HELD_MAX: usize = 16;

type Look<Q, A> = Arc<dyn Fn(&Q) -> A + Send + Sync>;

/// `Q` is what is asked, and `A` the answer.
pub struct Aside<Q, A> {
    thread: &'static str,
    /// For the log: what is not answered.
    what: &'static str,
    look: Look<Q, A>,
    patience: Duration,
    /// The questions that threads wait for: their lists, and the places in these.
    held: Vec<(Arc<List<Q, A>>, usize)>,
    logged: bool,
}

/// The questions of one call. None where a thread waits already.
struct List<Q, A> {
    questions: Vec<Option<Q>>,
    page: Mutex<Page<A>>,
    changed: Condvar,
}

struct Page<A> {
    answers: Vec<Option<A>>,
    /// The place of the question that is asked now. The thread that finds another place here than its own was given up.
    at: usize,
    /// When it was asked.
    since: Instant,
    /// How many threads were given up and still have no answer.
    late: usize,
}

impl<Q, A> List<Q, A> {
    fn page(&self) -> MutexGuard<'_, Page<A>> {
        self.page.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread: answers from one place on.
    fn answer(&self, mut place: usize, look: &Look<Q, A>) {
        while let Some(question) = self.questions.get(place) {
            let answer = question.as_ref().map(|question| look(question));
            let mut page = self.page();
            if let Some(reply) = page.answers.get_mut(place) {
                *reply = answer;
            }
            if page.at != place {
                page.late -= 1;
                self.changed.notify_one();
                return;
            }
            place += 1;
            page.at = place;
            page.since = Instant::now();
        }
        self.changed.notify_one();
    }

    /// Waits until all is done, or one is silent for too long: then gives up its thread and returns its place.
    fn silent(&self, silence: Duration) -> Option<usize> {
        let mut page = self.page();
        while page.at < self.questions.len() {
            let passed = page.since.elapsed();
            if passed >= silence {
                let place = page.at;
                page.at += 1;
                page.since = Instant::now();
                page.late += 1;
                return Some(place);
            }
            page = self.wait(page, silence - passed);
        }
        None
    }

    fn wait_for_late(&self, patience: Duration) {
        let end = Instant::now() + patience;
        let mut page = self.page();
        while page.late > 0 && Instant::now() < end {
            page = self.wait(page, end.saturating_duration_since(Instant::now()));
        }
    }

    fn wait<'a>(&self, page: MutexGuard<'a, Page<A>>, time: Duration) -> MutexGuard<'a, Page<A>> {
        let waited = self.changed.wait_timeout(page, time);
        waited.unwrap_or_else(PoisonError::into_inner).0
    }
}

impl<Q: PartialEq + Send + Sync + 'static, A: Send + 'static> Aside<Q, A> {
    /// `thread` is the name of the thread, `what` for the log what it is asked for, and `look` finds an answer.
    pub fn new(
        thread: &'static str,
        what: &'static str,
        look: impl Fn(&Q) -> A + Send + Sync + 'static,
    ) -> Self {
        Self {
            thread,
            what,
            look: Arc::new(look),
            patience: PATIENCE,
            held: Vec::new(),
            logged: false,
        }
    }

    /// How many threads still have no answer.
    #[cfg(test)]
    pub fn waiting(&self) -> usize {
        let held = self.held.iter();
        let silent = held.filter(|(list, place)| {
            let page = list.page();
            page.answers.get(*place).is_some_and(Option::is_none)
        });
        silent.count()
    }

    /// For questions that a system that works needs longer for.
    pub fn with_patience(mut self, patience: Duration) -> Self {
        self.patience = patience;
        self
    }

    /// One reply for each question, in their order. None when there is no answer yet.
    pub fn ask(&mut self, questions: Vec<Q>) -> Vec<Option<A>> {
        self.forget_answered();
        let held = self
            .held
            .iter()
            .map(|(list, place)| list.questions.get(*place));
        let held: Vec<&Q> = held.flatten().flatten().collect();
        let count = questions.len();
        let questions = questions.into_iter();
        let list = Arc::new(List {
            questions: questions
                .map(|q| (!held.contains(&&q)).then_some(q))
                .collect(),
            page: Mutex::new(Page {
                answers: (0..count).map(|_| None).collect(),
                at: 0,
                since: Instant::now(),
                late: 0,
            }),
            changed: Condvar::new(),
        });
        let mut place = 0;
        while place < count && self.start(&list, place) {
            let Some(silent) = list.silent(self.patience / SILENCE) else {
                break;
            };
            tracing::debug!("no answer yet about {}", self.what);
            self.held.push((list.clone(), silent));
            place = silent + 1;
        }
        list.wait_for_late(self.patience);
        self.forget_answered();
        // the places stay, for those that are late
        list.page().answers.iter_mut().map(Option::take).collect()
    }

    fn forget_answered(&mut self) {
        self.held.retain(|(list, place)| {
            let page = list.page();
            page.answers.get(*place).is_none_or(Option::is_none)
        });
    }

    /// Lets a new thread answer from one place on.
    fn start(&mut self, list: &Arc<List<Q, A>>, place: usize) -> bool {
        if self.held.len() >= HELD_MAX {
            if !self.logged {
                self.logged = true;
                let what = self.what;
                tracing::warn!("{HELD_MAX} threads wait for {what}; there will be no more");
            }
            return false;
        }
        let (list, look) = (list.clone(), self.look.clone());
        let thread = Builder::new().name(self.thread.into());
        let started = thread.spawn(move || list.answer(place, &look));
        started
            .inspect_err(|error| tracing::debug!("cannot ask for {}: {error}", self.what))
            .is_ok()
    }
}

#[cfg(test)]
mod tests;
