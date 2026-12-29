// SPDX-License-Identifier: GPL-3.0-or-later
//! The history of charts, on request of the parent. The oldest requests come first, whatever the host, so that all charts
//! of a parent get complete together. The number of threads limits how much is read and kept in memory at once.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use nd_base::Seconds;
use nd_stream_proto::replication::ResponseWriter;
use parking_lot::{Condvar, Mutex};

use super::{
    answer,
    host::{HostStream, Session, wall_seconds},
    outbox::Traffic,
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
}

/// By the start of the range, then by age.
type Turn = (Seconds, u64);

#[derive(Default)]
struct Queue {
    jobs: BTreeMap<Turn, Job>,
    turns: HashMap<(u64, String), Turn>,
    /// Those of sessions whose buffer is full.
    parked: HashMap<u64, BTreeMap<String, Job>>,
    count: u64,
    is_stopped: bool,
}

#[derive(Default)]
pub(crate) struct Replicator {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl Queue {
    fn add(&mut self, job: Job) {
        self.count += 1;
        let turn = (job.range.after, self.count);
        let key = (job.session.id, job.chart.clone());
        if let Some(old) = self.turns.insert(key, turn) {
            self.jobs.remove(&old);
        }
        self.jobs.insert(turn, job);
    }
    fn next(&mut self) -> Option<Job> {
        while let Some((_, job)) = self.jobs.pop_first() {
            self.turns.remove(&(job.session.id, job.chart.clone()));
            // under the lock of the queue, so that `resume` cannot come between the question and the parking
            if !job.host.outbox.is_full() {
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
        if let Some(parked) = queue.parked.get_mut(&session.id) {
            parked.remove(chart);
        }
        queue.add(Job {
            host: host.clone(),
            session,
            chart: chart.to_string(),
            range,
        });
        drop(queue);
        self.changed.notify_one();
    }
    /// The buffer of the session has room again.
    pub fn resume(&self, session: Session) {
        let mut queue = self.queue.lock();
        for job in queue.parked.remove(&session.id).into_iter().flatten() {
            queue.add(job.1);
        }
        drop(queue);
        self.changed.notify_all();
    }
    pub fn discard(&self, session: Session) {
        let mut queue = self.queue.lock();
        queue.parked.remove(&session.id);
        queue.jobs.retain(|_, job| job.session != session);
        queue.turns.retain(|(id, _), _| *id != session.id);
    }
    pub fn has_requests(&self, session: Session) -> bool {
        let queue = self.queue.lock();
        queue.parked.contains_key(&session.id)
            || queue.jobs.values().any(|job| job.session == session)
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
            job.run();
        }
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
