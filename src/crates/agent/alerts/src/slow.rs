// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries that take long. The rules run one after the other, so each of these would hold up all others. After its first run
//! that takes too long, such a query runs on threads of its own. Its rule judges each of its answers once, and keeps its alerts
//! as they are until the next one is there.
use netdata_alert_rules::query::Row;
use std::{
    collections::HashMap,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

type Outcome = Result<Vec<Row>, String>;

/// Which rule reads an answer: its name, and how many rules before it have the same name and query. It stays the same when the
/// files are loaded again, unless such a rule was added or removed before it.
pub(crate) type Reader = (String, u32);

/// The readers of rules in the order of the engine, by their names and queries.
pub(crate) fn readers<'a>(
    rules: impl Iterator<Item = (&'a str, &'a str)>,
) -> impl Iterator<Item = Reader> {
    let mut before: HashMap<(&str, &str), u32> = HashMap::new();
    rules.map(move |(name, query)| {
        let count = before.entry((name, query)).or_default();
        *count += 1;
        (name.to_owned(), *count - 1)
    })
}

/// An older answer says nothing about now.
const LATEST: Duration = Duration::from_secs(5 * 60);
/// A rule that runs less often than this waits for its query. The first answer would be too old at the next run, so the rule
/// would miss two of its rare runs after each start; and it seldom holds up the others.
pub(crate) const OFTEN: Duration = LATEST;
/// So long before a rule is due the answer is ready, when the query takes as long as the last time.
const EARLY: Duration = Duration::from_secs(1);
/// A query that no rule asked for in this time is forgotten.
const UNUSED: Duration = Duration::from_secs(2 * 5 * 60);

pub(crate) const NO_ANSWER: &str =
    "its query takes long, so it runs apart from the others: there is no answer yet";
/// The rule has read the last answer. This only keeps its alerts as they are, and is never shown.
pub(crate) const NOT_NEW: &str = "its query takes long: there is no new answer yet";

/// The text of a query, and how many milliseconds before the run of the rule its time is.
type Key = (String, i64);

/// What a rule gets for a query that runs apart.
#[derive(Debug, PartialEq)]
pub(crate) enum Taken {
    /// No answer, or one that is too old.
    Waiting,
    /// The rule has judged this answer before.
    Old,
    /// With the moment, by the clock of the day, at which it was asked.
    Answer(Outcome, i64),
}

struct Answer {
    at: Instant,
    at_ms: i64,
    outcome: Outcome,
    /// Who has judged it, and at which run.
    readers: HashMap<Reader, i64>,
}

struct Slow {
    /// Not that of one that was there before under the same key.
    id: u64,
    /// The earliest time at which a rule wants the next answer. None: no rule has asked since the last run began.
    wanted: Option<Instant>,
    /// One thread at most runs it.
    is_running: bool,
    answer: Option<Answer>,
    took: Duration,
    asked: Instant,
}

#[derive(Default)]
struct State {
    queries: HashMap<Key, Slow>,
    last_id: u64,
    is_stopped: bool,
}

/// The queries that run apart. Each rule that reads one says when it wants the next answer, and the earliest wish counts, so
/// rules with the same text ask as often as the most frequent of them. The threads take the query that has waited longest.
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
        nd_base::lock(&self.state)
    }

    /// The query took longer than the rules can wait. It runs again at once.
    pub(crate) fn add(&self, text: &str, offset_ms: i64) {
        let mut state = self.lock();
        let now = Instant::now();
        state
            .queries
            .retain(|_, slow| slow.is_running || slow.asked.elapsed() < UNUSED);
        state.last_id += 1;
        let id = state.last_id;
        let key = (text.to_owned(), offset_ms);
        state.queries.entry(key).or_insert(Slow {
            id,
            wanted: Some(now),
            is_running: false,
            answer: None,
            took: Duration::ZERO,
            asked: now,
        });
        drop(state);
        self.wake.notify_all();
    }

    /// What there is for a rule. None for a query that is not here: the caller asks it. `reader`: a rule that judges each
    /// answer once, at its run `run_ms`; None for a mere look. `next_due`: when the rule runs again. `quick`: a query that
    /// took less than half of it goes back to the caller.
    pub(crate) fn take(
        &self,
        text: &str,
        offset_ms: i64,
        reader: Option<&Reader>,
        run_ms: i64,
        next_due: Duration,
        quick: Duration,
    ) -> Option<Taken> {
        let key = (text.to_owned(), offset_ms);
        let mut state = self.lock();
        let slow = state.queries.get_mut(&key)?;
        if slow.answer.is_some() && slow.took < quick / 2 {
            state.queries.remove(&key);
            return None;
        }
        slow.asked = Instant::now();
        // it may take longer than the last time
        let wanted = slow.asked + next_due.saturating_sub(2 * slow.took + EARLY);
        let taken = match &mut slow.answer {
            None => Taken::Waiting,
            Some(answer) if answer.at.elapsed() > LATEST => Taken::Waiting,
            Some(answer) => match reader {
                // an error changes no alert, so it can be told again
                Some(reader) if answer.outcome.is_ok() => {
                    let read_at = *answer.readers.entry(reader.clone()).or_insert(run_ms);
                    if read_at == run_ms {
                        Taken::Answer(answer.outcome.clone(), answer.at_ms)
                    } else {
                        Taken::Old
                    }
                }
                _ => Taken::Answer(answer.outcome.clone(), answer.at_ms),
            },
        };
        // the first answer is on its way
        if slow.answer.is_some() || !slow.is_running {
            slow.wanted = Some(slow.wanted.map_or(wanted, |before| before.min(wanted)));
            drop(state);
            self.wake.notify_all();
        }
        Some(taken)
    }

    pub(crate) fn stop(&self) {
        self.lock().is_stopped = true;
        self.wake.notify_all();
    }

    /// Waits for a query that is due, and runs it with `ask`, which gets the text and the offset, and returns the answer and
    /// the moment at which it asked. False after [`stop`](Self::stop). Several threads can do this.
    pub(crate) fn answer_next(&self, ask: impl Fn(&str, i64) -> (Outcome, i64)) -> bool {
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
                .filter(|(_, slow)| !slow.is_running)
                .filter_map(|(key, slow)| Some((slow.wanted?, key, slow)))
                .min_by_key(|(wanted, ..)| *wanted);
            let pause = match next {
                None => None,
                Some((wanted, key, slow)) => {
                    let pause = wanted.saturating_duration_since(Instant::now());
                    if pause.is_zero() {
                        slow.wanted = None;
                        slow.is_running = true;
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

    fn answer(&self, job: Job, ask: impl Fn(&str, i64) -> (Outcome, i64)) {
        let at = Instant::now();
        let (outcome, at_ms) = ask(&job.key.0, job.key.1);
        let mut state = self.lock();
        if let Some(slow) = state.queries.get_mut(&job.key)
            && slow.id == job.id
        {
            slow.is_running = false;
            slow.took = at.elapsed();
            slow.answer = Some(Answer {
                at,
                at_ms,
                outcome,
                readers: HashMap::new(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread};

    use nd_test::{in_time, wait_until};

    const QUICK: Duration = Duration::from_millis(20);
    const NEVER: Duration = Duration::ZERO;
    const SOON: Duration = Duration::ZERO;
    const HOUR: Duration = Duration::from_secs(3600);

    fn row(value: f64) -> Outcome {
        Ok(vec![Row {
            labels: Vec::new(),
            value,
        }])
    }

    fn rule(name: &str) -> Reader {
        (name.to_owned(), 0)
    }

    /// The query whose turn it is. Without one a thread would wait for ever.
    fn next(queries: &Arc<Queries>) -> Job {
        let queries = Arc::clone(queries);
        in_time("a query that is due", move || queries.wait()).expect("no stop")
    }

    /// The query "a" is run now, takes `took` and gives `value`.
    fn run(queries: &Arc<Queries>, took: Duration, value: f64) {
        let job = next(queries);
        queries.answer(job, |_, _| {
            thread::sleep(took);
            (row(value), 7)
        });
    }

    fn take(queries: &Queries, name: &str, run_ms: i64, due: Duration) -> Option<Taken> {
        queries.take("a", 0, Some(&rule(name)), run_ms, due, NEVER)
    }

    fn wanted_in(queries: &Queries) -> Option<Duration> {
        let state = queries.lock();
        let wanted = state.queries[&("a".to_owned(), 0)].wanted?;
        Some(wanted.saturating_duration_since(Instant::now()))
    }

    #[test]
    fn each_rule_reads_an_answer_once() {
        let queries = Arc::<Queries>::default();
        assert_eq!(take(&queries, "x", 1, SOON), None);
        queries.add("a", 0);
        assert_eq!(take(&queries, "x", 1, SOON), Some(Taken::Waiting));
        run(&queries, NEVER, 1.0);
        let answer = || Some(Taken::Answer(row(1.0), 7));
        assert_eq!(take(&queries, "x", 2, SOON), answer());
        // the same run, after a defect
        assert_eq!(take(&queries, "x", 2, SOON), answer());
        assert_eq!(take(&queries, "x", 3, SOON), Some(Taken::Old));
        assert_eq!(take(&queries, "y", 3, SOON), answer());
        // a mere look takes nothing
        let look = queries.take("a", 0, None, 4, SOON, NEVER);
        assert_eq!(look, answer());
    }

    #[test]
    fn a_query_that_is_quick_again_goes_back_to_its_rule() {
        let queries = Arc::<Queries>::default();
        queries.add("a", 0);
        run(&queries, NEVER, 1.0);
        assert_eq!(queries.take("a", 0, None, 1, SOON, QUICK), None);
        assert_eq!(queries.take("a", 0, None, 1, SOON, QUICK), None);
    }

    /// The fault: the next run of the query was that of the rule which read first.
    #[test]
    fn the_most_frequent_rule_says_how_often_a_query_runs() {
        let queries = Arc::<Queries>::default();
        queries.add("a", 0);
        run(&queries, QUICK, 1.0);
        take(&queries, "seldom", 1, HOUR);
        assert!(wanted_in(&queries).unwrap() > HOUR / 2);
        take(&queries, "often", 1, Duration::from_secs(10));
        assert!(wanted_in(&queries).unwrap() < Duration::from_secs(10));
        take(&queries, "seldom", 2, HOUR);
        assert!(wanted_in(&queries).unwrap() < Duration::from_secs(10));
    }

    /// The fault: a rule that came while its query ran made a second thread run it too.
    #[test]
    fn a_query_runs_on_one_thread_and_the_others_get_their_turn() {
        let queries = Arc::<Queries>::default();
        queries.add("a", 0);
        run(&queries, NEVER, 1.0);
        take(&queries, "x", 1, SOON);
        let first = next(&queries);
        take(&queries, "x", 2, SOON);
        queries.add("b", 0);
        assert_eq!(next(&queries).key.0, "b");
        // "a" is wanted again, and runs when it has ended
        queries.answer(first, |_, _| (row(2.0), 8));
        assert_eq!(next(&queries).key.0, "a");
    }

    #[test]
    fn stop_ends_the_threads() {
        let queries = Arc::<Queries>::default();
        let threads = [(); 2].map(|()| {
            let queries = Arc::clone(&queries);
            thread::spawn(move || queries.answer_next(|_, _| (row(1.0), 0)))
        });
        // mostly they wait by then; the test holds either way
        thread::sleep(QUICK);
        queries.stop();
        wait_until("the threads to end", || {
            threads.iter().all(|thread| thread.is_finished())
        });
        for thread in threads {
            assert!(!thread.join().unwrap());
        }
    }

    #[test]
    fn readers_are_told_apart() {
        let rules = [("a", "up"), ("b", "up"), ("a", "up"), ("a", "down")];
        let numbers: Vec<_> = readers(rules.into_iter()).map(|reader| reader.1).collect();
        assert_eq!(numbers, [0, 0, 1, 0]);
    }
}
