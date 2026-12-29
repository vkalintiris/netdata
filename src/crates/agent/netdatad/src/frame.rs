// SPDX-License-Identifier: GPL-3.0-or-later
//! The frame for the parts of the daemon: how they are started, stopped, and run periodically.
//!
//! A part is started by a function that gets what it needs as arguments and returns what others need of it; the order
//! of these calls in [`crate::daemon`] is the order of the start. While it starts, it says with [`Parts::on_stop`] how it
//! is stopped. The stops run in the order of [`Step`], which is the one of C, and within a step in the reverse order of
//! the start. So nothing global is needed: [`Parts`] owns the ends, the daemon owns the rest.
//!
//! Where work runs:
//!
//! - The daemon has one tokio runtime. Tasks on it only wait: for the network, for processes, for time.
//! - What blocks runs on the blocking threads of the runtime, for which [`Parts::every_blocking`] and
//!   `tokio::task::spawn_blocking` are: files, SQLite, every endpoint of the API.
//! - What works all the time has a thread of its own, which its crate starts: the writer of the metadata, the writers of
//!   dbengine, the training of machine learning, a collector that must not be late. As a task it would take a worker of
//!   the runtime from everybody else.
//! - The watcher of the shutdown has a thread, as the runtime may be what hangs.
//!
//! A panic in work that the frame started is a fatal error, as the daemon would go on without a part and nobody would
//! know. A part that can go on without one of its modules catches the panics of that itself.

use std::pin::Pin;
use std::time::Duration;

use nd_log::fatal;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, timeout_at};
use tokio_util::sync::CancellationToken;

use crate::shutdown::{Step, Timeline};

type Ending = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The result of work of the frame. `None` when the runtime ended before it.
async fn unless_panicked<T>(part: &str, work: JoinHandle<T>) -> Option<T> {
    match work.await {
        Ok(result) => Some(result),
        Err(e) if e.is_panic() => fatal!("'{part}' panicked"),
        Err(_) => None,
    }
}

struct Stop {
    step: Step,
    part: &'static str,
    run: Box<dyn FnOnce() -> Ending + Send>,
}

#[derive(Default)]
pub struct Parts {
    stops: Vec<Stop>,
}

impl Parts {
    /// Makes `stop` run in `step` of the shutdown. When it is not finished within the limit of the step it is dropped
    /// and named in the status file. Work that blocks has to go to `spawn_blocking`: only then the limit has an effect.
    pub fn on_stop<F: Future<Output = ()> + Send + 'static>(
        &mut self,
        step: Step,
        part: &'static str,
        stop: impl FnOnce() -> F + Send + 'static,
    ) {
        self.stops.push(Stop {
            step,
            part,
            run: Box::new(move || Box::pin(stop())),
        });
    }

    /// [`Self::on_stop`] for a stop that blocks.
    pub fn on_stop_blocking(
        &mut self,
        step: Step,
        part: &'static str,
        stop: impl FnOnce() + Send + 'static,
    ) {
        self.on_stop(step, part, move || async move {
            unless_panicked(part, tokio::task::spawn_blocking(stop)).await;
        });
    }

    /// Runs a task until `step`, which cancels the token that `task` gets and waits for its end.
    pub fn task<F: Future<Output = ()> + Send + 'static>(
        &mut self,
        step: Step,
        part: &'static str,
        task: impl FnOnce(CancellationToken) -> F,
    ) {
        let token = CancellationToken::new();
        let work = tokio::spawn(task(token.clone()));
        let running = tokio::spawn(unless_panicked(part, work));
        self.on_stop(step, part, move || async move {
            token.cancel();
            let _ = running.await;
        });
    }

    /// Calls `work` every `period` on a thread that may block, until `step`. A call that takes longer delays the next.
    pub fn every_blocking(
        &mut self,
        step: Step,
        part: &'static str,
        period: Duration,
        mut work: impl FnMut() + Send + 'static,
    ) {
        self.task(step, part, move |stopping| async move {
            let mut ticks = tokio::time::interval(period);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = stopping.cancelled() => return,
                    _ = ticks.tick() => {}
                }
                let done = tokio::task::spawn_blocking(move || {
                    work();
                    work
                });
                match unless_panicked(part, done).await {
                    Some(again) => work = again,
                    None => return,
                }
            }
        });
    }

    /// Calls `work` on a thread that may block as long as it says that there is more, and again every `period`, until
    /// `step`. So the stop waits for one piece of the work only.
    pub fn while_blocking(
        &mut self,
        step: Step,
        part: &'static str,
        period: Duration,
        mut work: impl FnMut() -> bool + Send + 'static,
    ) {
        self.task(step, part, move |stopping| async move {
            while !stopping.is_cancelled() {
                let done = tokio::task::spawn_blocking(move || {
                    let more = work();
                    (work, more)
                });
                let Some((again, more)) = unless_panicked(part, done).await else {
                    return;
                };
                work = again;
                if !more {
                    tokio::select! {
                        () = stopping.cancelled() => {}
                        () = tokio::time::sleep(period) => {}
                    }
                }
            }
        });
    }

    /// Runs every step. `true` when nothing had to be given up.
    pub async fn stop(self, timeline: &Timeline) -> bool {
        let mut complete = true;
        let mut stops = self.stops;
        // stable: the order of the start stays within a step
        stops.sort_by_key(|s| s.step);
        for &step in Step::ALL {
            let begun = timeline.step_begins(step);
            let deadline = Instant::now() + step.limit();
            let later = stops.split_off(stops.partition_point(|s| s.step <= step));
            for stop in std::mem::replace(&mut stops, later).into_iter().rev() {
                if timeout_at(deadline, (stop.run)()).await.is_err() {
                    timeline.gave_up(step, stop.part);
                    complete = false;
                }
            }
            timeline.step_ends(step, begun);
        }
        complete
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::status::tests::status_in;

    #[tokio::test]
    async fn stops_follow_the_steps_and_reverse_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut parts = Parts::default();
        for (step, name) in [
            (Step::Databases, "database"),
            (Step::Workers, "first"),
            (Step::Workers, "second"),
            (Step::RefuseWork, "queries"),
        ] {
            let order = order.clone();
            parts.on_stop(step, name, move || async move {
                order.lock().unwrap().push(name);
            });
        }
        let timeline = Timeline::begin(status_in(dir.path()));
        assert!(parts.stop(&timeline).await);
        timeline.end();
        let order = order.lock().unwrap();
        assert_eq!(*order, ["queries", "second", "first", "database"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_that_does_not_stop_is_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let mut parts = Parts::default();
        let (tell, told) = tokio::sync::oneshot::channel();
        parts.on_stop(Step::Databases, "last", move || async move {
            tell.send(()).unwrap();
        });
        parts.on_stop(Step::Workers, "stuck", std::future::pending::<()>);
        let timeline = Timeline::begin(status_in(dir.path()));
        assert!(!parts.stop(&timeline).await);
        timeline.end();
        told.await.unwrap();
    }

    #[tokio::test]
    async fn periodic_work_runs_until_its_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut parts = Parts::default();
        let count = Arc::new(Mutex::new(0));
        let counted = count.clone();
        parts.every_blocking(
            Step::Maintenance,
            "maintenance",
            Duration::from_millis(1),
            move || *counted.lock().unwrap() += 1,
        );
        while *count.lock().unwrap() < 3 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let timeline = Timeline::begin(status_in(dir.path()));
        assert!(parts.stop(&timeline).await);
        timeline.end();
        assert_eq!(Arc::strong_count(&count), 1);
    }
}
