// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries that take long. The rules run one after the other, so each of these would hold up all others. After its first run
//! that takes too long, such a query runs on threads of its own, and its rule uses the last answer.
use netdata_alert_rules::query::Row;
use std::{
    collections::HashMap,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

type Outcome = Result<Vec<Row>, String>;

/// An older answer says nothing about now.
const LATEST: Duration = Duration::from_secs(5 * 60);
/// A rule that runs less often than this waits for its query. The first answer would be too old at the next run, so the rule
/// would miss two of its rare runs after each start; and it seldom holds up the others.
pub(crate) const OFTEN: Duration = LATEST;
/// So long before the rule is due the answer is ready, when the query takes as long as the last time.
const EARLY: Duration = Duration::from_secs(1);

pub(crate) const NO_ANSWER: &str =
    "its query takes long, so it runs apart from the others: there is no answer yet";

/// The text of a query, and how many milliseconds before the run of the rule its time is.
type Key = (String, i64);

struct Slow {
    /// Not that of one that was there before under the same key.
    id: u64,
    /// When the query runs again. None while it runs, and until its rule took the answer.
    next: Option<Instant>,
    /// The last answer, and the moment it is for.
    answer: Option<(Instant, Outcome)>,
    took: Duration,
}

#[derive(Default)]
struct State {
    queries: HashMap<Key, Slow>,
    last_id: u64,
    is_stopped: bool,
}

#[derive(Default)]
pub(crate) struct Queries {
    state: Mutex<State>,
    wake: Condvar,
}

/// A query that is due.
struct Job {
    key: Key,
    id: u64,
}

impl Queries {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The query took longer than the rules can wait. It runs again at once.
    pub(crate) fn add(&self, text: &str, offset_ms: i64) {
        let mut state = self.lock();
        state.last_id += 1;
        let slow = Slow {
            id: state.last_id,
            next: Some(Instant::now()),
            answer: None,
            took: Duration::ZERO,
        };
        state.queries.insert((text.to_owned(), offset_ms), slow);
        drop(state);
        self.wake.notify_one();
    }

    /// The last answer. None for a query that is not here: the caller asks it. `next_due`: when the rule runs again; the next
    /// answer is for shortly before. `quick`: a query that took half of it goes back to the caller.
    pub(crate) fn take(
        &self,
        text: &str,
        offset_ms: i64,
        next_due: Duration,
        quick: Duration,
    ) -> Option<Outcome> {
        let key = (text.to_owned(), offset_ms);
        let mut state = self.lock();
        let slow = state.queries.get_mut(&key)?;
        let Some((at, outcome)) = &slow.answer else {
            return Some(Err(NO_ANSWER.into()));
        };
        let is_old = at.elapsed() > LATEST;
        let outcome = if is_old {
            Err(NO_ANSWER.into())
        } else {
            outcome.clone()
        };
        if slow.took < quick / 2 {
            state.queries.remove(&key);
            return (!is_old).then_some(outcome);
        }
        if slow.next.is_none() {
            // it may take longer than the last time
            let pause = next_due.saturating_sub(2 * slow.took + EARLY);
            slow.next = Some(Instant::now() + pause);
            drop(state);
            self.wake.notify_one();
        }
        Some(outcome)
    }

    /// The rules are other ones.
    pub(crate) fn clear(&self) {
        self.lock().queries.clear();
    }

    pub(crate) fn stop(&self) {
        self.lock().is_stopped = true;
        self.wake.notify_all();
    }

    /// Waits for a query that is due, and runs it with `ask`, which gets the text and the offset. False after
    /// [`stop`](Self::stop). Several threads can do this.
    pub(crate) fn answer_next(&self, ask: impl Fn(&str, i64) -> Outcome) -> bool {
        let Some(job) = self.wait() else { return false };
        self.answer(job, ask);
        true
    }

    fn wait(&self) -> Option<Job> {
        let mut state = self.lock();
        loop {
            if state.is_stopped {
                return None;
            }
            let queries = state.queries.iter_mut();
            let next = queries
                .filter_map(|(key, slow)| Some((slow.next?, key, slow)))
                .min_by_key(|(next, ..)| *next);
            let pause = match next {
                None => None,
                Some((next, key, slow)) => {
                    let pause = next.saturating_duration_since(Instant::now());
                    if pause.is_zero() {
                        slow.next = None;
                        let (key, id) = (key.clone(), slow.id);
                        return Some(Job { key, id });
                    }
                    Some(pause)
                }
            };
            state = match pause {
                None => self
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(pause) => {
                    let woken = self.wake.wait_timeout(state, pause);
                    woken.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }

    fn answer(&self, job: Job, ask: impl Fn(&str, i64) -> Outcome) {
        let start = Instant::now();
        let outcome = ask(&job.key.0, job.key.1);
        let mut state = self.lock();
        if let Some(slow) = state.queries.get_mut(&job.key)
            && slow.id == job.id
        {
            slow.took = start.elapsed();
            slow.answer = Some((start, outcome));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};

    const QUICK: Duration = Duration::from_millis(20);
    const SOON: Duration = Duration::ZERO;

    fn row(value: f64) -> Outcome {
        Ok(vec![Row {
            labels: Vec::new(),
            value,
        }])
    }

    fn until<T>(mut look: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(found) = look() {
                return found;
            }
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_slow_query_is_answered_apart_until_it_is_quick() {
        let queries = Queries::default();
        assert_eq!(queries.take("a", 0, SOON, QUICK), None);
        queries.add("a", 7);
        assert_eq!(
            queries.take("a", 7, SOON, QUICK),
            Some(Err(NO_ANSWER.into()))
        );
        // each answer waits until the test wants it
        let (send, receive) = mpsc::channel::<(f64, Duration)>();
        let receive = Mutex::new(receive);
        let ask = |text: &str, offset: i64| {
            assert_eq!((text, offset), ("a", 7));
            let (value, pause) = receive.lock().unwrap().recv().unwrap();
            thread::sleep(pause);
            row(value)
        };
        thread::scope(|scope| {
            scope.spawn(|| while queries.answer_next(ask) {});
            send.send((1.0, QUICK)).unwrap();
            let take = || queries.take("a", 7, SOON, QUICK);
            assert_eq!(until(|| take().filter(Result::is_ok)), row(1.0));
            // the next one is asked, and the last answer serves meanwhile
            assert_eq!(take(), Some(row(1.0)));
            send.send((2.0, Duration::ZERO)).unwrap();
            let is_new = |answer: &Outcome| *answer == row(2.0);
            assert!(until(|| take().filter(is_new)).is_ok());
            // that one was quick: the rules ask themselves again
            assert_eq!(take(), None);
            queries.stop();
        });
    }

    #[test]
    fn the_answer_for_a_rule_that_runs_seldom_is_asked_just_before() {
        let queries = Queries::default();
        queries.add("a", 0);
        let job = queries.wait().unwrap();
        queries.answer(job, |_, _| {
            thread::sleep(QUICK);
            row(1.0)
        });
        let hour = Duration::from_secs(3600);
        assert_eq!(queries.take("a", 0, hour, QUICK), Some(row(1.0)));
        let state = queries.lock();
        let next = state.queries[&("a".to_owned(), 0)].next.unwrap();
        let pause = next.saturating_duration_since(Instant::now());
        assert!(pause > hour - Duration::from_secs(60) && pause < hour - EARLY);
    }

    #[test]
    fn an_answer_for_other_rules_is_dropped() {
        let queries = Queries::default();
        queries.add("a", 0);
        let job = queries.wait().unwrap();
        queries.clear();
        queries.add("a", 0);
        queries.answer(job, |_, _| row(1.0));
        assert_eq!(
            queries.take("a", 0, SOON, QUICK),
            Some(Err(NO_ANSWER.into()))
        );
    }
}
