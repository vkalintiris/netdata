// SPDX-License-Identifier: GPL-3.0-or-later
//! The history of charts, on request of the parent, in the order of [`super::turns`], whatever the host. The number of
//! threads limits how much is read and kept in memory at once.

use std::{
    collections::{BTreeMap, HashMap},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use nd_base::Seconds;
use nd_stream_proto::{handshake::HandshakeReason, replication::ResponseWriter};
use parking_lot::{Condvar, Mutex};

use super::{
    answer,
    host::{HostStream, Session, wall_seconds},
    outbox::Traffic,
    turns::{SLOT, Turn, Turns},
};

/// How often to look whether more urgent queries are done.
const PAUSE: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub after: Seconds,
    pub before: Seconds,
    /// The parent wants the live samples after this answer.
    pub start_streaming: bool,
}

struct Job {
    host: Arc<HostStream>,
    session: Session,
    chart: String,
    range: Range,
    turn: Turn,
}

#[derive(Default)]
struct Queue {
    jobs: Turns<Job>,
    /// Of those in `jobs`, by session and chart.
    turns: HashMap<(u64, String), Turn>,
    /// Those of sessions whose buffer is full.
    parked: HashMap<u64, BTreeMap<String, Job>>,
    is_stopped: bool,
}

pub(crate) struct Replicator {
    queue: Mutex<Queue>,
    changed: Condvar,
    /// The slots of requests are counted from here.
    started: Instant,
    /// The next answer fails by a bug.
    #[cfg(test)]
    pub panics: std::sync::atomic::AtomicBool,
}

impl Default for Replicator {
    fn default() -> Self {
        Self {
            queue: Mutex::default(),
            changed: Condvar::new(),
            started: Instant::now(),
            #[cfg(test)]
            panics: Default::default(),
        }
    }
}

impl Queue {
    /// A request that comes now. It takes the place of one for the same chart that waits.
    fn request(&mut self, slot: u64, mut job: Job) {
        let session = job.session.id;
        let parked = self.parked.get_mut(&session);
        let parked = parked.and_then(|parked| parked.remove(&job.chart));
        let queued = self.turns.get(&(session, job.chart.clone())).copied();
        if let Some(queued) = queued {
            self.jobs.remove(queued);
        }
        let earlier = queued.or(parked.map(|parked| parked.turn));
        job.turn = self.jobs.turn(slot, job.range.after, earlier);
        self.queue(job);
    }
    fn queue(&mut self, job: Job) {
        let key = (job.session.id, job.chart.clone());
        self.turns.insert(key, job.turn);
        self.jobs.insert(job.turn, job);
    }
    fn next(&mut self) -> Option<Job> {
        while let Some((turn, job)) = self.jobs.pop() {
            self.turns.remove(&(job.session.id, job.chart.clone()));
            // under the lock of the queue, so that `resume` cannot come between the question and the parking
            if !job.host.outbox.is_full() {
                self.jobs.served(turn);
                return Some(job);
            }
            self.park(job);
        }
        None
    }
    fn park(&mut self, job: Job) {
        let of_session = self.parked.entry(job.session.id).or_default();
        of_session.insert(job.chart.clone(), job);
    }
}

impl Replicator {
    /// A later request for a chart takes the place of one that waits.
    pub fn add(&self, host: &Arc<HostStream>, session: Session, chart: &str, range: Range) {
        let slot = self.started.elapsed().as_secs() / SLOT.as_secs();
        self.add_in_slot(slot, host, session, chart, range);
    }
    fn add_in_slot(
        &self,
        slot: u64,
        host: &Arc<HostStream>,
        session: Session,
        chart: &str,
        range: Range,
    ) {
        host.replication.requests.fetch_add(1, Ordering::Relaxed);
        let is_known = host
            .host
            .upgrade()
            .is_some_and(|host| host.chart_by_id(chart).is_some());
        if !is_known {
            // also a bound: requests in the queue are for charts that exist
            let mut answer = ResponseWriter::new(session.capabilities);
            answer.unknown_chart(chart, wall_seconds());
            let text = answer.into_text();
            let outbox = &host.outbox;
            let _ = outbox.commit(session.id, Traffic::Replication, text.as_bytes());
            host.replication.answers.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let mut queue = self.queue.lock();
        queue.request(
            slot,
            Job {
                host: host.clone(),
                session,
                chart: chart.to_string(),
                range,
                turn: Turn::default(),
            },
        );
        drop(queue);
        self.changed.notify_one();
    }
    /// The buffer of the session has room again.
    pub fn resume(&self, session: Session) {
        let mut queue = self.queue.lock();
        for job in queue.parked.remove(&session.id).into_iter().flatten() {
            queue.queue(job.1);
        }
        drop(queue);
        self.changed.notify_all();
    }
    pub fn discard(&self, session: Session) {
        let mut queue = self.queue.lock();
        queue.parked.remove(&session.id);
        queue.jobs.retain(|job| job.session != session);
        queue.turns.retain(|(id, _), _| *id != session.id);
    }
    pub fn has_requests(&self, session: Session) -> bool {
        let queue = self.queue.lock();
        queue.parked.contains_key(&session.id)
            || queue.jobs.requests().any(|job| job.session == session)
    }
    pub fn stop(&self) {
        let mut queue = self.queue.lock();
        *queue = Queue {
            is_stopped: true,
            ..Queue::default()
        };
        drop(queue);
        self.changed.notify_all();
    }

    /// One thread. `may_run` is false while others need the storage more.
    pub fn work(&self, may_run: impl Fn() -> bool) {
        loop {
            let job = {
                let mut queue = self.queue.lock();
                loop {
                    if queue.is_stopped {
                        return;
                    }
                    if queue.jobs.is_empty() {
                        self.changed.wait(&mut queue);
                    } else if !may_run() {
                        self.changed.wait_for(&mut queue, PAUSE);
                    } else if let Some(job) = queue.next() {
                        break job;
                    }
                }
            };
            let (host, session) = (job.host.clone(), job.session);
            let answer = AssertUnwindSafe(|| {
                #[cfg(test)]
                self.panic_if_told();
                job.run();
            });
            // the thread goes on: the answer is lost, so its session ends and the parent asks again
            if catch_unwind(answer).is_err() {
                tracing::error!(
                    "an answer with history failed by a bug: connecting to the parent again"
                );
                host.outbox
                    .give_up(session.id, HandshakeReason::INTERNAL_ERROR);
            }
        }
    }

    #[cfg(test)]
    fn panic_if_told(&self) {
        let told = self.panics.swap(false, Ordering::Relaxed);
        assert!(!told, "a test makes this answer fail");
    }
}

impl Job {
    fn run(self) {
        let Some(host) = self.host.host.upgrade() else {
            return;
        };
        if let Some(chart) = host.chart_by_id(&self.chart) {
            answer::send(&chart, &self.host, &self.session, self.range);
        } else {
            let mut answer = ResponseWriter::new(self.session.capabilities);
            answer.unknown_chart(&self.chart, wall_seconds());
            let text = answer.into_text().into_bytes();
            let _ = self
                .host
                .outbox
                .commit_long(self.session.id, Traffic::Replication, text);
        }
        self.host
            .replication
            .answers
            .fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use nd_stream_proto::Capabilities;

    use super::super::{
        tests::child::{Child, chart, conf},
        turns::EMPTY_IN_A_ROW,
    };
    use super::*;

    /// A queue that no thread serves, for children that all have the chart `system.a`.
    struct Waiting {
        replicator: Replicator,
        host: Arc<HostStream>,
        _child: Child,
    }

    impl Waiting {
        fn new() -> Self {
            let mut settings = conf("127.0.0.1:1");
            settings.buffer_max_size = 1_000_000;
            let child = Child::new(settings);
            chart(&child.local, "a", 1);
            Self {
                replicator: Replicator::default(),
                host: HostStream::of_or_new(&child.local, &child.sender.shared),
                _child: child,
            }
        }
        fn ask(&self, slot: u64, id: u64, after: Seconds) {
            let range = Range {
                after,
                before: after + 1,
                start_streaming: true,
            };
            self.replicator
                .add_in_slot(slot, &self.host, session(id), "system.a", range);
        }
        fn next(&self) -> Option<u64> {
            self.replicator
                .queue
                .lock()
                .next()
                .map(|job| job.session.id)
        }
    }

    fn session(id: u64) -> Session {
        Session {
            id,
            capabilities: Capabilities::empty(),
        }
    }

    #[test]
    fn requests_of_a_slot_go_by_their_start() {
        let waiting = Waiting::new();
        for (id, after) in [(1, 300), (2, 100), (3, 200), (4, 200)] {
            waiting.ask(1, id, after);
        }
        let order: Vec<_> = std::iter::from_fn(|| waiting.next()).collect();
        assert_eq!(order, [2, 3, 4, 1]);
    }

    #[test]
    fn older_requests_that_keep_coming_do_not_hold_one_back_for_ever() {
        const CHILDREN: u64 = 200;
        let waiting = Waiting::new();
        waiting.ask(0, 1, 1_000_000);
        for id in 2..=CHILDREN {
            waiting.ask(0, id, 100);
        }
        // every child that is answered asks for the next part, 100 answers in a slot
        for answered in 0..1000 {
            let id = waiting.next().unwrap();
            if id == 1 {
                assert!(answered < 2 * CHILDREN, "{answered}");
                return;
            }
            waiting.ask(1 + answered / 100, id, 100 + answered as Seconds);
        }
        panic!("it starves");
    }

    #[test]
    fn requests_without_a_range_do_not_take_all_turns() {
        let waiting = Waiting::new();
        waiting.ask(0, 1, 500);
        waiting.ask(0, 2, 600);
        for turn in [1, 2] {
            for _ in 0..EMPTY_IN_A_ROW {
                waiting.ask(0, 3, 0);
                assert_eq!(waiting.next(), Some(3));
            }
            waiting.ask(0, 3, 0);
            assert_eq!(waiting.next(), Some(turn));
        }
        assert_eq!(waiting.next(), Some(3));
        assert_eq!(waiting.next(), None);
    }

    #[test]
    fn a_request_that_is_made_again_keeps_its_place() {
        let waiting = Waiting::new();
        waiting.ask(0, 1, 500);
        waiting.ask(1, 2, 100);
        waiting.ask(2, 1, 700);
        assert_eq!(waiting.next(), Some(1));
        assert_eq!(waiting.next(), Some(2));
        assert_eq!(waiting.next(), None);
    }

    #[test]
    fn a_full_buffer_does_not_move_a_request_back() {
        let waiting = Waiting::new();
        let host = &waiting.host;
        host.outbox.open(session(1), 1_000_000);
        // more than half of it, in parts that do not make it grow
        let text = vec![b' '; host.outbox.max() / 10 * 3];
        for _ in 0..2 {
            host.outbox.commit(1, Traffic::Data, &text).unwrap();
        }
        waiting.ask(0, 1, 500);
        assert_eq!(waiting.next(), None);
        waiting.ask(2, 1, 700);
        assert_eq!(waiting.next(), None);
        // the buffer is empty again
        host.outbox.open(session(1), 1_000_000);
        waiting.ask(1, 2, 100);
        waiting.replicator.resume(session(1));
        assert_eq!(waiting.next(), Some(1));
        assert_eq!(waiting.next(), Some(2));
    }
}
