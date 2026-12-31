// SPDX-License-Identifier: GPL-3.0-or-later
//! Asks the system what it may never answer.
//!
//! Some questions about a process lead into memory or paths that its user chose, and these can be on a file system whose
//! server is gone. Others wait in the kernel until the process has started its program, which can be on such a file system
//! too. The kernel holds whoever asks, and nothing ends that. So a thread asks, and we wait for it only for a
//! moment. A thread that is held is left to itself and another one takes its place, up to a small number of them.
//!
//! Questions are handed over many at a time, since waking a thread costs more than most answers.

use std::{
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        mpsc::{Receiver, Sender, channel},
    },
    thread::{Builder, JoinHandle},
    time::{Duration, Instant},
};

/// How long one answer may take. Any system that works is faster.
const PATIENCE: Duration = Duration::from_millis(250);
/// How long all answers of a round may take.
const ROUND: Duration = Duration::from_millis(500);
/// Threads that may be held at the same time.
const HELD_MAX: usize = 8;
/// The same because of one user. Without it one could use them all up, for all others too.
const HELD_PER_USER: usize = 2;

#[derive(Debug, PartialEq, Eq)]
pub enum Reply<A> {
    Answer(A),
    /// It held the thread that asked.
    Silent,
    /// There was no time or thread for it. It can be asked in the next round.
    Unasked,
}

type Look<Q, A> = Arc<dyn Fn(&Q) -> A + Send + Sync>;

/// `Q` is what is asked, always together with the user whom it is about, and `A` the answer.
pub struct Aside<Q, A> {
    thread: &'static str,
    /// For the log: what is not answered.
    what: &'static str,
    look: Look<Q, A>,
    patience: Duration,
    round: Duration,
    worker: Option<Worker<Q, A>>,
    held: Vec<Held>,
    left: Duration,
    logged: bool,
}

struct Worker<Q, A> {
    jobs: Sender<Job<Q, A>>,
    thread: JoinHandle<()>,
}

struct Held {
    user: u32,
    thread: JoinHandle<()>,
}

/// The questions from the place `from` on.
struct Job<Q, A> {
    questions: Arc<Vec<(u32, Q)>>,
    from: usize,
    /// Users that nothing is asked about.
    refused: Vec<u32>,
    sheet: Arc<Sheet<A>>,
}

/// Where the thread writes its replies, one after the other.
struct Sheet<A> {
    page: Mutex<Page<A>>,
    full: Condvar,
}

struct Page<A> {
    replies: Vec<Reply<A>>,
    wanted: usize,
    /// When the last reply came.
    since: Instant,
    /// Nobody waits any more.
    given_up: bool,
}

impl<A> Sheet<A> {
    fn new(wanted: usize) -> Self {
        let page = Page {
            replies: Vec::with_capacity(wanted),
            wanted,
            since: Instant::now(),
            given_up: false,
        };
        Self {
            page: Mutex::new(page),
            full: Condvar::new(),
        }
    }

    fn page(&self) -> MutexGuard<'_, Page<A>> {
        self.page.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// False when nobody waits any more.
    fn add(&self, reply: Reply<A>) -> bool {
        let mut page = self.page();
        page.replies.push(reply);
        page.since = Instant::now();
        if page.replies.len() == page.wanted {
            self.full.notify_one();
        }
        !page.given_up
    }

    /// The replies that came in time, and whether the next one is missing because it takes too long.
    fn wait(&self, patience: Duration, limit: Duration) -> (Vec<Reply<A>>, bool) {
        let end = Instant::now() + limit;
        let mut page = self.page();
        loop {
            if page.replies.len() == page.wanted {
                return (std::mem::take(&mut page.replies), false);
            }
            let (now, silent) = (Instant::now(), page.since + patience);
            if now >= silent.min(end) {
                page.given_up = true;
                return (std::mem::take(&mut page.replies), now >= silent);
            }
            let waited = self.full.wait_timeout(page, silent.min(end) - now);
            page = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

fn answer_all<Q, A>(jobs: &Receiver<Job<Q, A>>, look: &Look<Q, A>) {
    for job in jobs {
        for (user, question) in job.questions.iter().skip(job.from) {
            let reply = if job.refused.contains(user) {
                Reply::Unasked
            } else {
                Reply::Answer(look(question))
            };
            if !job.sheet.add(reply) {
                return;
            }
        }
    }
}

impl<Q: Send + Sync + 'static, A: Send + 'static> Aside<Q, A> {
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
            round: ROUND,
            worker: None,
            held: Vec::new(),
            left: ROUND,
            logged: false,
        }
    }

    /// For questions that a system that works needs longer for.
    pub fn with_time(mut self, patience: Duration, round: Duration) -> Self {
        (self.patience, self.round, self.left) = (patience, round, round);
        self
    }

    /// Whether a question about this user still holds a thread.
    pub fn is_held_by(&mut self, user: u32) -> bool {
        self.held.retain(|held| !held.thread.is_finished());
        self.held.iter().any(|held| held.user == user)
    }

    /// Begins a round, which has its own time.
    pub fn begin_round(&mut self) {
        self.left = self.round;
    }

    /// One reply for each question, in their order.
    pub fn ask(&mut self, questions: Vec<(u32, Q)>) -> Vec<Reply<A>> {
        let questions = Arc::new(questions);
        let mut replies = Vec::with_capacity(questions.len());
        while replies.len() < questions.len() {
            let Some(sheet) = self.hand_over(&questions, replies.len()) else {
                break;
            };
            let start = Instant::now();
            let (came, silent) = sheet.wait(self.patience, self.left);
            self.left = self.left.saturating_sub(start.elapsed());
            replies.extend(came);
            let Some((user, _)) = questions.get(replies.len()) else {
                break;
            };
            if let Some(Worker { thread, .. }) = self.worker.take() {
                let user = *user;
                self.held.push(Held { user, thread });
            }
            if silent {
                replies.push(Reply::Silent);
            }
        }
        replies.resize_with(questions.len(), || Reply::Unasked);
        replies
    }

    /// None when there is no time or no thread for it.
    fn hand_over(&mut self, questions: &Arc<Vec<(u32, Q)>>, from: usize) -> Option<Arc<Sheet<A>>> {
        self.held.retain(|held| !held.thread.is_finished());
        if self.held.len() >= HELD_MAX && !self.logged {
            self.logged = true;
            tracing::warn!(
                "{} threads wait for {}; there will be no more of them",
                self.held.len(),
                self.what
            );
        }
        if self.left.is_zero() || self.held.len() >= HELD_MAX {
            return None;
        }
        let of = |user| self.held.iter().filter(|held| held.user == user).count();
        let users = self.held.iter().map(|held| held.user);
        let refused = users.filter(|user| of(*user) >= HELD_PER_USER).collect();
        let sheet = Arc::new(Sheet::new(questions.len() - from));
        let job = Job {
            questions: questions.clone(),
            from,
            refused,
            sheet: sheet.clone(),
        };
        self.worker()?.jobs.send(job).ok()?;
        Some(sheet)
    }

    fn worker(&mut self) -> Option<&Worker<Q, A>> {
        // it ends by itself only after a panic
        if self
            .worker
            .as_ref()
            .is_none_or(|worker| worker.thread.is_finished())
        {
            let (jobs, received) = channel();
            let look = self.look.clone();
            let thread = Builder::new()
                .name(self.thread.into())
                .spawn(move || answer_all(&received, &look))
                .inspect_err(|error| tracing::debug!("cannot ask for {}: {error}", self.what))
                .ok()?;
            self.worker = Some(Worker { jobs, thread });
        }
        self.worker.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Doubles numbers. Those from 100 on hold the thread until `release` is dropped.
    fn doubling(release: &Arc<Mutex<()>>) -> Aside<u32, u32> {
        let release = release.clone();
        Aside::new("test", "a test", move |number| {
            if *number >= 100 {
                drop(release.lock());
            }
            number * 2
        })
    }

    #[test]
    fn one_that_is_silent_does_not_cost_the_others_their_answers() {
        let release = Arc::new(Mutex::new(()));
        let mut aside = doubling(&release);
        let guard = release.lock().unwrap();
        let replies = aside.ask(vec![(1, 1), (1, 100), (2, 2), (3, 3)]);
        use Reply::{Answer, Silent, Unasked};
        assert_eq!(replies, [Answer(2), Silent, Answer(4), Answer(6)]);

        // a second one of this user, and then no more
        aside.begin_round();
        let replies = aside.ask(vec![(1, 100), (1, 1), (2, 2)]);
        assert_eq!(replies, [Silent, Unasked, Answer(4)]);

        drop(guard);
        while aside.held.iter().any(|held| !held.thread.is_finished()) {
            std::thread::yield_now();
        }
        aside.begin_round();
        assert_eq!(aside.ask(vec![(1, 100), (1, 1)]), [Answer(200), Answer(2)]);
        assert!(aside.held.is_empty());
    }

    #[test]
    fn a_round_and_the_number_of_threads_have_a_limit() {
        let release = Arc::new(Mutex::new(()));
        let mut aside = doubling(&release);
        let _guard = release.lock().unwrap();
        let all: Vec<(u32, u32)> = (0..50).map(|user| (user, 100)).collect();
        let start = Instant::now();
        let replies = aside.ask(all.clone());
        assert!(start.elapsed() < ROUND * 4);
        assert_eq!(replies.len(), all.len());
        assert_eq!(replies.last(), Some(&Reply::Unasked));

        while aside.held.len() < HELD_MAX {
            aside.begin_round();
            aside.ask(all.clone());
        }
        // now nobody waits any more
        aside.begin_round();
        let start = Instant::now();
        assert_eq!(aside.ask(vec![(99, 1)]), [Reply::Unasked]);
        assert!(start.elapsed() < PATIENCE);
        assert!(aside.logged);
    }
}
