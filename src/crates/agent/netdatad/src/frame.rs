// SPDX-License-Identifier: GPL-3.0-or-later
//! The frame for the parts of the daemon: how they are started, stopped, and run periodically.
//!
//! A part is started by a function that gets the engines; the order of these calls in [`crate::boot`] is the order of the
//! start. While it starts, it says with [`Parts::on_stop`] how it is stopped. The stops run in the order of [`Step`], which is
//! the one of C, and within a step at the same time ([`Step::is_together`]) or in the reverse order of the start. So nothing
//! global is needed: [`Parts`] owns the ends, [`crate::boot::Agent`] has the rest.
//!
//! Where work runs:
//!
//! - The daemon has one tokio runtime. Tasks on it only wait: for the network, for processes, for time.
//! - What blocks runs on the blocking threads of the runtime, for which [`Parts::every_blocking`] and
//!   `tokio::task::spawn_blocking` are: files, SQLite, every endpoint of the API.
//! - What works all the time has a thread of its own, which its crate starts: the writer of the metadata, the writers of
//!   dbengine, the training of machine learning, a collector that must not be late; [`Parts::thread`] is for such work. As a task it would take a worker of
//!   the runtime from everybody else.
//! - The watcher of the shutdown has a thread, as the runtime may be what hangs.
//!
//! A panic in work that the frame started is a fatal error, as the daemon would go on without a part and nobody would
//! know. So a panic must not get this far where the work can go on: the crates catch it at the smallest piece that can be
//! given up or started again (a request, a plugin, a child, an exporter, a batch of writes), and log it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use nd_log::fatal;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, timeout_at};
use tokio_util::sync::CancellationToken;

use crate::shutdown::{Left, Step, Timeline};
use nd_base::now_us;

/// What the steps after the storing need of the time that the daemon has at its end.
pub const FOR_THE_REST: Duration = Duration::from_secs(10);

/// A part that still does not stop so long before the watcher ends the daemon is given up like any other: what is stored is
/// safe, and the watcher would report a crash.
const FOR_THE_EXIT: Duration = Duration::from_secs(5);

type Ending = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The result of work of the frame. `None` when the runtime ended before it.
async fn unless_panicked<T>(part: &str, work: JoinHandle<T>) -> Option<T> {
    match work.await {
        Ok(result) => Some(result),
        Err(e) if e.is_panic() => fatal!("'{part}' panicked"),
        Err(_) => None,
    }
}

/// The time to the next multiple of `every`, and a part of a second more: the kernel and the collectors have finished the
/// second then.
fn until_tick(now_us: u64, every: Duration) -> Duration {
    const LATER: Duration = Duration::from_millis(400);
    let every = u64::try_from(every.as_micros()).unwrap_or(u64::MAX).max(1);
    Duration::from_micros(every - now_us % every) + LATER
}

struct Stop {
    step: Step,
    part: &'static str,
    /// It gets how long the daemon has until its watcher ends it.
    run: Box<dyn FnOnce(Left) -> Ending + Send>,
}

/// The order of the stop, from what was given in the order of the start: each step, and in it the last started first.
fn in_order<T>(
    started: impl IntoIterator<Item = T>,
    step_of: impl Fn(&T) -> Step,
) -> impl Iterator<Item = (Step, Vec<T>)> {
    let mut left: Vec<T> = started.into_iter().collect();
    left.reverse();
    // stable: the reverse of the start stays within a step
    left.sort_by_key(&step_of);
    Step::ALL.iter().map(move |&step| {
        let later = left.split_off(left.partition_point(|s| step_of(s) <= step));
        (step, std::mem::replace(&mut left, later))
    })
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
            run: Box::new(move |_| Box::pin(stop())),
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

    /// [`Self::on_stop_blocking`] for one that can take all the time that the daemon has left, and is told how much that is.
    pub fn on_stop_with_time(
        &mut self,
        step: Step,
        part: &'static str,
        stop: impl FnOnce(Left) + Send + 'static,
    ) {
        self.stops.push(Stop {
            step,
            part,
            run: Box::new(move |left| {
                Box::pin(async move {
                    unless_panicked(part, tokio::task::spawn_blocking(move || stop(left))).await;
                })
            }),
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

    /// Runs `work` on a thread of its own until `step`, which calls `stop` and waits for its end. The charts of the daemon
    /// tell by the name of a thread what it works for (`nd_pulse::subsystem_of`).
    pub fn thread(
        &mut self,
        step: Step,
        part: &'static str,
        name: &str,
        stop: impl FnOnce() + Send + 'static,
        work: impl FnOnce() + Send + 'static,
    ) {
        let guarded = move || {
            // the hook has logged it
            if catch_unwind(AssertUnwindSafe(work)).is_err() {
                fatal!("'{part}' panicked");
            }
        };
        let running = match std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(guarded)
        {
            Ok(running) => running,
            Err(e) => fatal!("cannot start the thread of '{part}': {e}"),
        };
        self.on_stop_blocking(step, part, move || {
            stop();
            // a panic ends the daemon by itself
            let _ = running.join();
        });
    }

    /// [`Self::thread`] for one that stores what it knows when it ends. `step` tells it to end and gives it a moment, but the
    /// shutdown goes on without it; `last` waits for it as long as there is time.
    pub fn thread_that_stores(
        &mut self,
        step: Step,
        last: Step,
        part: &'static str,
        name: &str,
        stop: impl FnOnce() + Send + 'static,
        work: impl FnOnce() + Send + 'static,
    ) {
        let ended = CancellationToken::new();
        let guard = ended.clone().drop_guard();
        let moment = step.limit() / 2;
        // the stop of the last step is the one that waits
        self.stops.push(Stop {
            step: last,
            part,
            run: Box::new({
                let ended = ended.clone();
                move |left| {
                    Box::pin(async move {
                        let time = left.without(FOR_THE_REST);
                        if tokio::time::timeout(time, ended.cancelled()).await.is_err() {
                            tracing::error!("'{part}' could not store everything in time");
                        }
                    })
                }
            }),
        });
        let guarded = move || {
            // the hook has logged it
            if catch_unwind(AssertUnwindSafe(work)).is_err() {
                fatal!("'{part}' panicked");
            }
            drop(guard);
        };
        if let Err(e) = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(guarded)
        {
            fatal!("cannot start the thread of '{part}': {e}");
        }
        self.on_stop(step, part, move || async move {
            unless_panicked(part, tokio::task::spawn_blocking(stop)).await;
            if tokio::time::timeout(moment, ended.cancelled())
                .await
                .is_err()
            {
                tracing::info!("'{part}' still stores, the shutdown goes on meanwhile");
            }
        });
    }

    /// Calls `work` on a thread of its own at each multiple of `every` on the wall clock, until `step`. It gets how late it
    /// is. Calls that are missed because one takes too long are skipped.
    pub fn ticking(
        &mut self,
        step: Step,
        part: &'static str,
        name: &str,
        every: Duration,
        mut work: impl FnMut(Duration) + Send + 'static,
    ) {
        let (stop, stopped) = mpsc::channel::<()>();
        self.thread(
            step,
            part,
            name,
            move || drop(stop),
            move || loop {
                let pause = until_tick(now_us(), every);
                let begun = std::time::Instant::now();
                let ended = stopped.recv_timeout(pause);
                if ended != Err(RecvTimeoutError::Timeout) {
                    return;
                }
                work(begun.elapsed().saturating_sub(pause));
            },
        );
    }

    /// What [`Self::stop`] does, in its order: every step, with the parts that it stops.
    pub fn plan(&self) -> Vec<(Step, Vec<&'static str>)> {
        in_order(&self.stops, |s| s.step)
            .map(|(step, stops)| (step, stops.iter().map(|s| s.part).collect()))
            .collect()
    }

    /// Runs every step. `true` when nothing had to be given up.
    pub async fn stop(self, timeline: &Timeline) -> bool {
        let mut complete = true;
        for (step, stops) in in_order(self.stops, |s| s.step) {
            let begun = timeline.step_begins(step);
            let left = timeline.left();
            let limit = left.share(step.limit()).min(left.without(FOR_THE_EXIT));
            let deadline = Instant::now() + limit;
            // the daemon tests compare these lines with a stored plan
            let together = if step.is_together() { " together" } else { "" };
            tracing::debug!("stopping step {step:?}{together}");
            // those of one step begin here all at once, or each when it is its turn
            let mut begun_now = Vec::new();
            for stop in stops {
                tracing::debug!("stopping part {}", stop.part);
                let ending = timeout_at(deadline, (stop.run)(timeline.left()));
                if step.is_together() {
                    begun_now.push((stop.part, tokio::spawn(ending)));
                } else if ending.await.is_err() {
                    timeline.gave_up(step, stop.part);
                    complete = false;
                }
            }
            for (part, ending) in begun_now {
                match ending.await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => {
                        timeline.gave_up(step, part);
                        complete = false;
                    }
                    Err(e) if e.is_panic() => fatal!("the stop of '{part}' panicked"),
                    // only the end of the runtime does this
                    Err(_) => complete = false,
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
    use crate::shutdown::DEADLINE;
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
        let plan = parts.plan();
        let steps: Vec<Step> = plan.iter().map(|(step, _)| *step).collect();
        assert_eq!(steps, Step::ALL);
        let planned: Vec<&str> = plan.into_iter().flat_map(|(_, parts)| parts).collect();
        let timeline = Timeline::begin(status_in(dir.path()), DEADLINE);
        assert!(parts.stop(&timeline).await);
        timeline.end();
        let order = order.lock().unwrap();
        assert_eq!(*order, ["queries", "second", "first", "database"]);
        assert_eq!(*order, planned);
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
        let timeline = Timeline::begin(status_in(dir.path()), DEADLINE);
        assert!(!parts.stop(&timeline).await);
        timeline.end();
        told.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_part_that_does_not_stop_takes_nothing_from_the_others_of_its_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut parts = Parts::default();
        let ended = Arc::new(Mutex::new(false));
        let done = ended.clone();
        parts.on_stop(Step::ExportersHealthWeb, "slow", move || async move {
            tokio::time::sleep(Step::ExportersHealthWeb.limit() / 2).await;
            *done.lock().unwrap() = true;
        });
        // the others are told first, as they were started later
        parts.on_stop(
            Step::ExportersHealthWeb,
            "stuck",
            std::future::pending::<()>,
        );
        parts.on_stop(Step::ExportersHealthWeb, "web", || {
            tokio::time::sleep(Step::ExportersHealthWeb.limit() * 3 / 4)
        });
        let timeline = Timeline::begin(status_in(dir.path()), DEADLINE);
        assert!(!parts.stop(&timeline).await);
        timeline.end();
        assert!(*ended.lock().unwrap());
    }

    #[tokio::test]
    async fn a_thread_that_stores_is_waited_for_later() {
        let dir = tempfile::tempdir().unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut parts = Parts::default();
        let (tell, told) = std::sync::mpsc::channel::<()>();
        let (stores, after) = (order.clone(), order.clone());
        parts.on_stop(Step::Metadata, "after", move || async move {
            after.lock().unwrap().push("after");
        });
        parts.thread_that_stores(
            Step::ExportersHealthWeb,
            Step::Metadata,
            "health",
            "HEALTH",
            || {},
            move || {
                // it cannot end before a later step has begun
                let _ = told.recv();
                stores.lock().unwrap().push("stored");
            },
        );
        let between = order.clone();
        parts.on_stop(Step::Workers, "between", move || async move {
            between.lock().unwrap().push("between");
            drop(tell);
        });
        let timeline = Timeline::begin(status_in(dir.path()), DEADLINE);
        assert!(parts.stop(&timeline).await);
        timeline.end();
        assert_eq!(*order.lock().unwrap(), ["between", "stored", "after"]);
    }

    #[tokio::test]
    async fn a_ticking_thread_ends_in_its_step() {
        let dir = tempfile::tempdir().unwrap();
        let mut parts = Parts::default();
        let (tell, told) = std::sync::mpsc::channel();
        let every = Duration::from_millis(10);
        parts.ticking(Step::Workers, "ticks", "TICKS", every, move |_| {
            tell.send(std::thread::current().name().map(str::to_owned))
                .unwrap();
        });
        let name = told.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(name.as_deref(), Some("TICKS"));
        let timeline = Timeline::begin(status_in(dir.path()), DEADLINE);
        assert!(parts.stop(&timeline).await);
        timeline.end();
        while told.try_recv().is_ok() {}
        assert!(told.recv().is_err(), "its sender is gone with it");
    }

    #[test]
    fn ticks_are_at_multiples_on_the_clock() {
        let every = Duration::from_secs(5);
        for (now, after) in [(0, 5_400_000), (4_999_999, 400_001), (5_000_000, 5_400_000)] {
            assert_eq!(until_tick(now, every).as_micros(), after, "{now}");
        }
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
        let timeline = Timeline::begin(status_in(dir.path()), DEADLINE);
        assert!(parts.stop(&timeline).await);
        timeline.end();
        assert_eq!(Arc::strong_count(&count), 1);
    }
}
