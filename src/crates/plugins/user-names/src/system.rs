// SPDX-License-Identifier: GPL-3.0-or-later
//! The names that this system knows.
//!
//! It may ask a server for them, which takes as long as it takes. So a thread of its own asks, one number after the other,
//! and calls wait for it only for a moment; the answer is there for a later call. The thread ends when there is nothing left
//! to ask. One that hangs is not joined by a second one.

use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::Builder,
    time::{Duration, Instant},
};

use indexmap::IndexSet;

/// Names are asked again after this time, for they may change.
const KEPT: Duration = Duration::from_secs(600);

pub struct System {
    state: Mutex<State>,
    answered: Condvar,
    ask: fn(u32) -> Option<String>,
    /// How long anybody waits for the same answer.
    patience: Duration,
}

struct Answer {
    /// The number when there is no name.
    name: Arc<str>,
    since: Instant,
}

#[derive(Default)]
struct State {
    answers: HashMap<u32, Answer>,
    /// What is still to be asked, with what is being asked now in front.
    open: IndexSet<u32>,
    /// Since when the thread waits for one answer. None: there is no thread.
    asking: Option<Instant>,
}

impl System {
    pub fn new(ask: fn(u32) -> Option<String>, patience: Duration) -> Self {
        Self {
            state: Mutex::default(),
            answered: Condvar::new(),
            ask,
            patience,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The thread: asks until nothing is open.
    fn answer(&self) {
        let mut state = self.state();
        while let Some(id) = state.open.first().copied() {
            state.asking = Some(Instant::now());
            // nobody waits for the lock while the system looks
            drop(state);
            let name = (self.ask)(id).filter(|name| !name.is_empty());
            let answer = Answer {
                name: name.unwrap_or_else(|| id.to_string()).into(),
                since: Instant::now(),
            };
            state = self.state();
            state.answers.insert(id, answer);
            state.open.shift_remove(&id);
            self.answered.notify_all();
        }
        state.asking = None;
    }

    /// None when the answer is not there at `end`, or when the thread waits for one for too long already.
    pub fn name(self: &Arc<Self>, id: u32, end: Instant) -> Option<Arc<str>> {
        let mut state = self.state();
        loop {
            if let Some(answer) = state.answers.get(&id)
                && answer.since.elapsed() < KEPT
            {
                return Some(answer.name.clone());
            }
            state.open.insert(id);
            let now = Instant::now();
            let since = if let Some(since) = state.asking {
                since
            } else {
                let system = self.clone();
                let thread = Builder::new().name("USERNAMES".into());
                thread
                    .spawn(move || system.answer())
                    .inspect_err(|error| tracing::debug!("cannot ask for names: {error}"))
                    .ok()?;
                *state.asking.insert(now)
            };
            let end = end.min(since + self.patience);
            if now >= end {
                return None;
            }
            let waited = self.answered.wait_timeout(state, end - now);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Takes out of `late` those that have an answer.
    pub fn take_answered(&self, late: &mut Vec<u32>) -> Vec<u32> {
        if late.is_empty() {
            return Vec::new();
        }
        let state = self.state();
        late.extract_if(.., |id| state.answers.contains_key(id))
            .collect()
    }

    /// The next one who wants this name gets it from the system.
    pub fn forget(&self, id: u32) {
        self.state().answers.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_that_hangs_holds_up_nobody_for_long() {
        fn ask(id: u32) -> Option<String> {
            if id == 1 {
                loop {
                    std::thread::park();
                }
            }
            Some(format!("user{id}"))
        }
        let patience = Duration::from_millis(300);
        let system = Arc::new(System::new(ask, patience));
        let name = |id| system.name(id, Instant::now() + patience);
        assert_eq!(name(2).as_deref(), Some("user2"));
        let start = Instant::now();
        assert_eq!(name(1), None);
        assert!(start.elapsed() >= patience);
        // it is known by now that the system hangs
        let start = Instant::now();
        for id in 3..1000 {
            assert_eq!(name(id), None);
        }
        assert!(start.elapsed() < patience * 20);
        assert_eq!(name(2).as_deref(), Some("user2"));
    }

    #[test]
    fn many_calls_get_all_names() {
        let minute = Duration::from_secs(60);
        let system = Arc::new(System::new(|id| Some(format!("user{id}")), minute));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for id in 0..200 {
                        let name = system.name(id, Instant::now() + minute);
                        assert_eq!(name, Some(format!("user{id}").into()));
                    }
                });
            }
        });
    }
}
