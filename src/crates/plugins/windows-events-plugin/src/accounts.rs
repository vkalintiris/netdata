// SPDX-License-Identifier: GPL-3.0-or-later
//! The names of users.
//!
//! The name of a user of a domain comes from another machine, which may not answer for a long time. So one thread asks,
//! and a query waits only a little in all. Rows whose name is not known by then have the id alone, and the next query
//! finds the name.

use std::{
    cell::Cell,
    collections::HashMap,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    time::{Duration, Instant},
};

use crate::event_log::EventLog;

/// How long one query waits for names, in all.
pub const PATIENCE: Duration = Duration::from_secs(3);
/// Then a name is asked for again: users get other names, and a domain that did not answer may do so now.
const KEPT: Duration = Duration::from_secs(3600);
const MOST: usize = 20_000;

/// A user as the columns show it. What is not known is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct User {
    pub sid: String,
    pub domain: String,
    pub name: String,
}

enum Known {
    Asked(Arc<User>),
    Answered(Arc<User>, Instant),
}

/// By the bytes of their ids.
type Users = HashMap<Box<[u8]>, Known>;

#[derive(Default)]
struct Shared {
    users: Mutex<Users>,
    answered: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Users> {
        self.users.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Accounts {
    shared: Arc<Shared>,
    /// What the thread has to find. Without the thread nobody gets a name.
    questions: Option<mpsc::Sender<Box<[u8]>>>,
}

impl Accounts {
    pub fn new<L: EventLog>(event_log: Arc<L>) -> Self {
        let shared = Arc::new(Shared::default());
        let (questions, asked) = mpsc::channel::<Box<[u8]>>();
        let for_thread = shared.clone();
        let thread = std::thread::Builder::new().name("ACCOUNTS".into());
        let started = thread.spawn(move || {
            for sid in asked {
                let mut user = User {
                    sid: event_log.sid_text(&sid).unwrap_or_default(),
                    ..User::default()
                };
                if let Some(account) = event_log.account(&sid) {
                    (user.domain, user.name) = (account.domain, account.name);
                }
                let known = Known::Answered(Arc::new(user), Instant::now());
                for_thread.lock().insert(sid, known);
                for_thread.answered.notify_all();
            }
        });
        if let Err(error) = &started {
            tracing::error!("cannot start the thread that finds the names of users: {error}");
        }
        Self {
            shared,
            questions: started.is_ok().then_some(questions),
        }
    }

    /// The user with an id. It waits for the name while `patience` lasts, and takes from it what it waited.
    pub fn user(
        &self,
        sid: &[u8],
        sid_text: impl FnOnce() -> Option<String>,
        patience: &Cell<Duration>,
    ) -> Arc<User> {
        let mut users = self.shared.lock();
        match users.get(sid) {
            Some(Known::Answered(user, at)) if at.elapsed() < KEPT => return user.clone(),
            Some(Known::Asked(user)) if patience.get().is_zero() => return user.clone(),
            Some(Known::Asked(_)) => {}
            _ => {
                if users.len() >= MOST {
                    users.retain(|_, known| matches!(known, Known::Asked(_)));
                }
                let nameless = Arc::new(User {
                    sid: sid_text().unwrap_or_default(),
                    ..User::default()
                });
                let asked = self.questions.as_ref();
                if asked.is_none_or(|questions| questions.send(sid.into()).is_err()) {
                    return nameless;
                }
                users.insert(sid.into(), Known::Asked(nameless));
            }
        }
        let started = Instant::now();
        let is_open = |users: &mut Users| matches!(users.get(sid), Some(Known::Asked(_)));
        let answered = &self.shared.answered;
        let wait = answered.wait_timeout_while(users, patience.get(), is_open);
        let (users, _) = wait.unwrap_or_else(PoisonError::into_inner);
        patience.set(patience.get().saturating_sub(started.elapsed()));
        match users.get(sid) {
            Some(Known::Asked(user) | Known::Answered(user, _)) => user.clone(),
            None => Arc::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeLog, SLOW_USER, SYSTEM};

    #[test]
    fn a_name_is_asked_for_once() {
        let log = Arc::new(FakeLog::default());
        let accounts = Accounts::new(log.clone());
        let patience = Cell::new(Duration::from_secs(60));
        for _ in 0..3 {
            let user = accounts.user(SYSTEM, || None, &patience);
            assert_eq!(user.sid, "S-1-5-18");
            assert_eq!((&*user.domain, &*user.name), ("NT AUTHORITY", "SYSTEM"));
        }
        assert_eq!(log.accounts_asked(), 1);
    }

    #[test]
    fn a_query_does_not_wait_for_long() {
        let log = Arc::new(FakeLog::default());
        let accounts = Accounts::new(log.clone());
        let patience = Cell::new(Duration::from_millis(20));
        let ask = || accounts.user(SLOW_USER, || Some("S-1-5-21".into()), &patience);
        let nameless = User {
            sid: "S-1-5-21".into(),
            ..User::default()
        };
        assert_eq!(*ask(), nameless);
        assert_eq!(patience.get(), Duration::ZERO);
        assert_eq!(*ask(), nameless);

        log.let_slow_user_answer();
        patience.set(Duration::from_secs(60));
        assert_eq!(ask().name, "slow");
    }
}
