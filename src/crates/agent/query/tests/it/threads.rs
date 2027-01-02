// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries with threads of their own. All queries of a process share the threads, and one that gets none proves nothing here,
//! so each test has a process of its own.

use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, ThreadId},
};

use nd_base::Seconds;
use nd_query::{Control, GroupBy, MetricInput, QueryError, execute, execute_observed};
use nd_storage::{Collector, Cursor, Metric, MetricGroup, Priority, Retention};
use uuid::Uuid;

use crate::{
    assert_same,
    fixture::{as_input, many},
    grouped, request,
};

const THREADS: usize = 4;

type Seen = Arc<Mutex<HashSet<ThreadId>>>;

/// Writes down who reads the metric.
struct Watched(Arc<dyn Metric>, Seen);

impl Metric for Watched {
    fn id(&self) -> Uuid {
        self.0.id()
    }
    fn retention(&self) -> Option<Retention> {
        self.0.retention()
    }
    fn update_every(&self) -> u32 {
        self.0.update_every()
    }
    fn collect(&self, update_every: u32, group: &Arc<dyn MetricGroup>) -> Box<dyn Collector> {
        self.0.collect(update_every, group)
    }
    fn query(&self, after: Seconds, before: Seconds, priority: Priority) -> Box<dyn Cursor> {
        self.1.lock().unwrap().insert(thread::current().id());
        self.0.query(after, before, priority)
    }
    fn page_time_to_close(&self) -> Option<Seconds> {
        self.0.page_time_to_close()
    }
}

/// So many metrics that they are worth [`THREADS`] threads, and who reads them.
fn metrics() -> (Vec<MetricInput>, Seen) {
    let seen = Seen::default();
    let mut metrics = many(1500);
    for tier in metrics.iter_mut().flat_map(|metric| &mut metric.tiers) {
        let metric = tier.take().unwrap().metric;
        *tier = as_input(Arc::new(Watched(metric, seen.clone())));
    }
    (metrics, seen)
}

fn control(threads: usize) -> Control<'static> {
    Control {
        threads,
        ..Control::default()
    }
}

/// How many threads have read since the last call. The calling one only waits when there are others.
fn readers(seen: &Seen) -> usize {
    let seen = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(seen.contains(&thread::current().id()), seen.len() == 1);
    seen.len()
}

#[test]
fn threads_change_nothing() {
    nd_test::alone!(|| {
        let (metrics, seen) = metrics();
        for request in [
            request(50),
            grouped(GroupBy::DIMENSION),
            grouped(GroupBy::INSTANCE),
        ] {
            let one = execute(&request, &metrics, &control(1)).unwrap();
            assert_eq!(readers(&seen), 1);
            let all = execute(&request, &metrics, &control(THREADS)).unwrap();
            assert_eq!(readers(&seen), THREADS);
            assert_same(&one, &all);
        }
    });
}

#[test]
fn progress_is_told_for_each_metric_on_the_calling_thread() {
    nd_test::alone!(|| {
        let (metrics, seen) = metrics();
        let request = request(10);
        let caller = thread::current().id();
        for threads in [1, THREADS] {
            let mut told = Vec::new();
            let observed = execute_observed(&request, &metrics, &control(threads), |done, all| {
                assert_eq!(thread::current().id(), caller);
                told.push((done, all));
            })
            .unwrap();
            assert_eq!(readers(&seen), threads);
            let all = told.len() - 1;
            assert!(all > 1 && all <= metrics.len());
            assert_eq!(told, (0..=all).map(|done| (done, all)).collect::<Vec<_>>());
            let unobserved = execute(&request, &metrics, &control(threads)).unwrap();
            assert_same(&observed, &unobserved);
            readers(&seen);
        }
    });
}

/// The threads wait to hand over their results when the query stops, and must end all the same.
#[test]
fn stops_in_the_middle() {
    nd_test::alone!(|| {
        let (metrics, seen) = metrics();
        let request = request(10);
        for threads in [1, THREADS] {
            let cancelled = AtomicBool::new(false);
            let control = Control {
                cancelled: Some(&cancelled),
                ..control(threads)
            };
            let mut last = 0;
            let answer = execute_observed(&request, &metrics, &control, |done, _| {
                last = done;
                if done == 40 {
                    cancelled.store(true, Ordering::Relaxed);
                }
            });
            assert_eq!(answer.unwrap_err(), QueryError::Cancelled);
            assert_eq!(readers(&seen), threads);
            assert!((40..1000).contains(&last), "{last}");
        }
    });
}
