// SPDX-License-Identifier: GPL-3.0-or-later
//! A question to the system that it may answer late or never. A thread of its own asks, and callers wait for a limited
//! time. While no answer comes nobody asks again, and nobody waits for it any more.

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::Builder,
    time::{Duration, Instant},
};

pub struct Aside<A> {
    shared: Arc<Shared<A>>,
    /// How long callers wait, from the moment the question was asked.
    patience: Duration,
}

struct Shared<A> {
    /// Only the thread that asks locks it.
    question: Mutex<Box<dyn FnMut() -> A + Send>>,
    state: Mutex<State<A>>,
    answered: Condvar,
}

struct State<A> {
    /// Since when a thread waits for the answer. None: there is no thread.
    asked: Option<Instant>,
    last: Option<A>,
    /// How many answers came.
    count: u64,
}

impl<A> Shared<A> {
    fn state(&self) -> MutexGuard<'_, State<A>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread.
    fn answer(&self) {
        let answer = {
            let mut question = self.question.lock().unwrap_or_else(PoisonError::into_inner);
            question()
        };
        let mut state = self.state();
        state.asked = None;
        state.last = Some(answer);
        state.count += 1;
        self.answered.notify_all();
    }
}

impl<A: Clone + Send + 'static> Aside<A> {
    pub fn new(patience: Duration, question: impl FnMut() -> A + Send + 'static) -> Self {
        let state = State {
            asked: None,
            last: None,
            count: 0,
        };
        Self {
            shared: Arc::new(Shared {
                question: Mutex::new(Box::new(question)),
                state: Mutex::new(state),
                answered: Condvar::new(),
            }),
            patience,
        }
    }

    /// Asks, unless a question is open, and waits for nothing.
    pub fn start(&self) {
        self.open(&mut self.shared.state());
    }

    /// When the open question was asked. None when there can be none.
    fn open(&self, state: &mut State<A>) -> Option<Instant> {
        if state.asked.is_none() {
            let shared = self.shared.clone();
            let thread = Builder::new().name("ASIDE".into());
            match thread.spawn(move || shared.answer()) {
                Ok(_) => state.asked = Some(Instant::now()),
                Err(error) => tracing::warn!("cannot start a thread: {error}"),
            }
        }
        state.asked
    }

    /// The answer to the question that is open now, or else to a new one. None when it does not come in time.
    pub fn ask(&self) -> Option<A> {
        let mut state = self.shared.state();
        let end = self.open(&mut state)? + self.patience;
        let before = state.count;
        while state.count == before {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let waited = self.shared.answered.wait_timeout(state, left);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        state.last.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn each_question_has_a_new_answer() {
        let mut count = 0;
        let aside = Aside::new(Duration::from_secs(60), move || {
            count += 1;
            count
        });
        assert_eq!((aside.ask(), aside.ask()), (Some(1), Some(2)));
    }

    #[test]
    fn a_system_that_hangs_holds_up_callers_only_once() {
        let (answer, wait) = mpsc::channel::<u32>();
        let patience = Duration::from_millis(200);
        let mut aside = Aside::new(patience, move || wait.recv().unwrap_or_default());
        let start = Instant::now();
        assert_eq!(aside.ask(), None);
        assert!(start.elapsed() >= patience);
        let start = Instant::now();
        for _ in 0..1000 {
            assert_eq!(aside.ask(), None);
        }
        // to wait for each of them would be minutes
        assert!(start.elapsed() < nd_test::LIMIT);

        // one question was asked, and after its answer there can be another
        answer.send(1).unwrap();
        nd_test::wait_until("the late answer", || aside.shared.state().asked.is_none());
        answer.send(2).unwrap();
        // what follows is not about patience
        aside.patience = nd_test::LIMIT;
        assert_eq!(aside.ask(), Some(2));
    }
}
