// SPDX-License-Identifier: GPL-3.0-or-later
//! The names that this system knows.
//!
//! It may ask a server for them, which takes as long as it takes. So a thread of its own asks, one number after the other,
//! and calls wait for it only for a moment; the answer is there for a later call. The thread ends when there is nothing left
//! to ask. One that hangs is not joined by a second one.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::Builder,
    time::{Duration, Instant},
};

use indexmap::IndexSet;

use crate::own::nameless;

/// Names are asked again after this time, for they may change. The old one counts until there is an answer.
const KEPT: Duration = Duration::from_secs(600);

/// None when there is no such number. An error when nobody can tell.
pub type Ask = fn(u32) -> io::Result<Option<String>>;

pub struct System {
    state: Mutex<State>,
    answered: Condvar,
    ask: Ask,
    /// How long anybody waits for the same answer.
    patience: Duration,
    kept: Duration,
}

struct Answer {
    /// None when it has no name, or when nobody could tell.
    name: Option<Arc<str>>,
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
    pub fn new(ask: Ask, patience: Duration) -> Self {
        Self {
            state: Mutex::default(),
            answered: Condvar::new(),
            ask,
            patience,
            kept: KEPT,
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
            let found = (self.ask)(id);
            state = self.state();
            let name = match found {
                Ok(name) => name.filter(|name| !name.is_empty()).map(Arc::from),
                Err(error) => {
                    tracing::debug!("cannot ask for the name of {id}: {error}");
                    state.answers.remove(&id).and_then(|known| known.name)
                }
            };
            let since = Instant::now();
            state.answers.insert(id, Answer { name, since });
            state.open.shift_remove(&id);
            self.answered.notify_all();
        }
        state.asking = None;
    }

    /// The number when it has no name. None when the answer is not there at `end`, or when the thread waits for one for too
    /// long already.
    pub fn name(self: &Arc<Self>, id: u32, end: Instant) -> Option<Arc<str>> {
        let mut state = self.state();
        loop {
            let known = state.answers.get(&id).map(|answer| {
                let name = answer.name.clone();
                (
                    name.unwrap_or_else(|| nameless(id).into()),
                    answer.since.elapsed() < self.kept,
                )
            });
            if let Some((name, true)) = known {
                return Some(name);
            }
            state.open.insert(id);
            let now = Instant::now();
            if state.asking.is_none() {
                let system = self.clone();
                let thread = Builder::new().name("USERNAMES".into());
                match thread.spawn(move || system.answer()) {
                    Ok(_) => state.asking = Some(now),
                    Err(error) => tracing::debug!("cannot ask for names: {error}"),
                }
            }
            if let Some((name, _)) = known {
                return Some(name);
            }
            let since = state.asking?;
            let end = end.min(since + self.patience);
            if now >= end {
                return None;
            }
            let waited = self.answered.wait_timeout(state, end - now);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Takes out of `late` those that have an answer, and returns those of them that have a name.
    pub fn take_answered(&self, late: &mut Vec<u32>) -> Vec<u32> {
        if late.is_empty() {
            return Vec::new();
        }
        let state = self.state();
        let answered = late.extract_if(.., |id| state.answers.contains_key(id));
        let has_name = |id: &u32| {
            let answer = state.answers.get(id);
            answer.is_some_and(|answer| answer.name.is_some())
        };
        // all of them are taken out
        let (named, _): (Vec<_>, Vec<_>) = answered.partition(has_name);
        named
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
        fn ask(id: u32) -> io::Result<Option<String>> {
            if id == 1 {
                loop {
                    std::thread::park();
                }
            }
            Ok(Some(format!("user{id}")))
        }
        let patience = Duration::from_millis(300);
        let system = Arc::new(System::new(ask, patience));
        let name = |id| system.name(id, Instant::now() + patience);
        // on a busy machine the first answer can take longer, and then it is there for a later call
        let first = nd_test::wait_for("the name of 2", || name(2));
        assert_eq!(&*first, "user2");
        let start = Instant::now();
        assert_eq!(name(1), None);
        assert!(start.elapsed() >= patience);
        // it is known by now that the system hangs
        let start = Instant::now();
        for id in 3..1000 {
            assert_eq!(name(id), None);
        }
        // to wait for each of them would be minutes
        assert!(start.elapsed() < nd_test::LIMIT);
        assert_eq!(name(2).as_deref(), Some("user2"));
    }

    #[test]
    fn many_calls_get_all_names() {
        let minute = Duration::from_secs(60);
        let system = Arc::new(System::new(|id| Ok(Some(format!("user{id}"))), minute));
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

    #[test]
    fn an_old_name_counts_until_there_is_a_new_one() {
        static ANSWER: Mutex<Result<Option<&str>, ()>> = Mutex::new(Ok(Some("old")));
        fn ask(_: u32) -> io::Result<Option<String>> {
            let answer = *ANSWER.lock().unwrap();
            let answer = answer.map(|name| name.map(String::from));
            answer.map_err(|()| io::ErrorKind::TimedOut.into())
        }
        let mut system = System::new(ask, Duration::from_secs(60));
        system.kept = Duration::ZERO;
        let system = Arc::new(system);
        let name = || {
            let name = system.name(1, Instant::now() + Duration::from_secs(60));
            nd_test::wait_until("the answer", || system.state().asking.is_none());
            name.unwrap()
        };
        assert_eq!(&*name(), "old");

        // the database hangs: nobody waits
        let mut answer = ANSWER.lock().unwrap();
        let end = Instant::now() + Duration::from_secs(60);
        for _ in 0..3 {
            assert_eq!(system.name(1, end).as_deref(), Some("old"));
        }
        // it is gone, and cannot be asked
        *answer = Err(());
        drop(answer);
        assert_eq!(&*name(), "old");
        assert_eq!(&*name(), "old");
        *ANSWER.lock().unwrap() = Ok(Some("new"));
        name();
        assert_eq!(&*name(), "new");
        *ANSWER.lock().unwrap() = Ok(None);
        name();
        assert_eq!(&*name(), "1");
    }
}
