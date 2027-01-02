// SPDX-License-Identifier: GPL-3.0-or-later
//! The steps of a shutdown, and the watcher that ends one that hangs.
//!
//! The steps, their order, their names in the logs and in the status file, and their time limits are those of C,
//! without the steps of C for which this daemon has nothing to stop. A part says in which step it stops, see
//! [`crate::frame::Parts`]. What does not finish within the limit of its step is abandoned and the shutdown goes on. The
//! watcher is for what the limits cannot reach, such as a disk that hangs: it is a thread of its own, not a task,
//! because the runtime may be what hangs.

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::daemon::Phase;
use crate::status::StatusFile;
use crate::system;

/// What a stop may take. systemd kills the daemon after 150 seconds. Windows can give less, when it goes down itself.
pub const DEADLINE: Duration = Duration::from_secs(135);

macro_rules! steps {
    ($($(#[$doc:meta])* $step:ident = $name:literal, $seconds:expr;)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
        pub enum Step {
            $($(#[$doc])* $step,)*
        }

        impl Step {
            pub const ALL: &'static [Self] = &[$(Self::$step,)*];

            /// The name that logs and the status file have for it.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$step => $name,)*
                }
            }

            /// How long its parts have together.
            pub fn limit(self) -> Duration {
                match self {
                    $(Self::$step => Duration::from_secs($seconds),)*
                }
            }
        }
    };
}

/// Storing what is in memory has all the time there is.
const ALL_THERE_IS: u64 = DEADLINE.as_secs();

steps! {
    /// Nothing new begins.
    RefuseWork =
        "disable maintenance, new queries, new web requests, new streaming connections and aclk", 5;
    Maintenance = "stop maintenance thread", 5;
    ExportersHealthWeb = "stop exporters, health and web servers threads", 3;
    CollectorsStreaming = "stop collectors and streaming threads", 20;
    Replication = "stop replication threads", 5;
    MachineLearning = "disable ML detection and training threads", 5;
    Contexts = "stop context thread", 5;
    CloudSync = "stop ACLK sync thread", 5;
    CloudConnection = "stop ACLK MQTT connection thread", 3;
    Workers = "stop all remaining worker threads", 20;
    MainThreads = "cancel main threads", 5;
    HostCollection = "stop collection for all hosts", ALL_THERE_IS;
    Storage = "stop dbengine tiers", ALL_THERE_IS;
    Metadata = "stop metasync threads", ALL_THERE_IS;
    Databases = "close SQL databases", ALL_THERE_IS;
    PidFile = "remove pid file", 5;
}

impl Step {
    /// Its parts do not need each other to stop, so they stop at the same time, and one that is slow takes nothing from the
    /// others. In the other steps a part stops after those that were started later.
    pub fn is_together(self) -> bool {
        matches!(
            self,
            Self::RefuseWork | Self::Maintenance | Self::ExportersHealthWeb
        )
    }

    fn number(self) -> usize {
        self as usize + 1
    }
}

/// What is left of the time of a stop.
#[derive(Clone, Copy, Debug)]
pub struct Left {
    time: Duration,
    /// The time of the whole stop.
    of: Duration,
}

impl Left {
    pub fn new(time: Duration, of: Duration) -> Self {
        Self { time, of }
    }

    /// What `usual` is in this stop: when all of it has less time than [`DEADLINE`], everything in it gets less.
    pub fn share(self, usual: Duration) -> Duration {
        if self.of >= DEADLINE {
            return usual;
        }
        usual.mul_f64(self.of.as_secs_f64() / DEADLINE.as_secs_f64())
    }

    /// The time left without the share of `reserve`.
    pub fn without(self, reserve: Duration) -> Duration {
        self.time.saturating_sub(self.share(reserve))
    }
}

fn text(duration: Duration) -> String {
    // zero reads "off"
    let us = i64::try_from(duration.as_micros())
        .unwrap_or(i64::MAX)
        .max(1);
    nd_text::duration::format(us, "us", true).unwrap_or_default()
}

struct Current {
    step: Step,
    timings: String,
}

struct Shared {
    status: Arc<StatusFile>,
    begun: Instant,
    deadline: Duration,
    /// `None` when the shutdown is over.
    current: Mutex<Option<Current>>,
    changed: Condvar,
}

/// A shutdown in progress. It writes down every step, and dies with the process when it takes too long.
pub struct Timeline(Arc<Shared>);

impl Timeline {
    /// `time` is what the stop may take.
    pub fn begin(status: Arc<StatusFile>, time: Duration) -> Self {
        Self::with_deadline(status, time, |step, timings, status| {
            status.shutdown_timeout(step.name(), timings);
            system::abort()
        })
    }

    fn with_deadline(
        status: Arc<StatusFile>,
        deadline: Duration,
        too_late: impl FnOnce(Step, &str, &StatusFile) + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            status,
            begun: Instant::now(),
            deadline,
            current: Mutex::new(Some(Current {
                step: Step::RefuseWork,
                timings: "info:  shutdown steps timings".to_owned(),
            })),
            changed: Condvar::new(),
        });
        let watched = shared.clone();
        let watcher = std::thread::Builder::new()
            .name("EXIT_WATCHER".to_owned())
            .spawn(move || watch(&watched, too_late));
        if let Err(e) = watcher {
            tracing::error!("Nothing watches this shutdown: cannot start the thread: {e}");
        }
        tracing::info!("Shutdown process started");
        Self(shared)
    }

    fn change<T>(&self, change: impl FnOnce(&mut Option<Current>) -> T) -> T {
        let mut current = nd_base::lock(&self.0.current);
        let result = change(&mut current);
        self.0.changed.notify_all();
        result
    }

    pub fn step_begins(&self, step: Step) -> Instant {
        system::tell(Phase::Stopping(step.limit().min(self.left().time)));
        let timings = self.change(|current| {
            let current = current.as_mut()?;
            current.step = step;
            Some(current.timings.clone())
        });
        tracing::info!(
            "shutdown step: [{}/{}] - {{at {}}} started '{}'...",
            step.number(),
            Step::ALL.len(),
            text(self.0.begun.elapsed()),
            step.name()
        );
        self.0
            .status
            .shutdown_step(Some(step.name()), &timings.unwrap_or_default());
        Instant::now()
    }

    pub fn step_ends(&self, step: Step, begun: Instant) {
        let took = text(begun.elapsed());
        self.change(|current| {
            if let Some(current) = current {
                current.timings.push_str(&format!(
                    "\n#{} '{}': {took}",
                    step.number(),
                    step.name()
                ));
            }
        });
        tracing::info!(
            "shutdown step: [{}/{}] - finished '{}' in {took}",
            step.number(),
            Step::ALL.len(),
            step.name()
        );
    }

    /// A part did not stop within the limit of its step.
    pub fn gave_up(&self, step: Step, part: &str) {
        tracing::error!(
            "shutdown step: [{}/{}] - '{part}' takes too long to stop - giving up...",
            step.number(),
            Step::ALL.len()
        );
        self.0.status.gave_up(part);
    }

    /// The time until the watcher ends the daemon.
    pub fn left(&self) -> Left {
        let Shared {
            begun, deadline, ..
        } = *self.0;
        Left::new(deadline.saturating_sub(begun.elapsed()), deadline)
    }

    /// Everything stopped, or was given up.
    pub fn end(self) {
        self.change(|current| *current = None);
        let took = self.0.begun.elapsed();
        tracing::info!("Shutdown process ended in {}", text(took));
        self.0.status.exited(took);
    }
}

fn watch(shared: &Shared, too_late: impl FnOnce(Step, &str, &StatusFile)) {
    let mut current = nd_base::lock(&shared.current);
    while let Some(now) = current.as_ref() {
        let left = shared.deadline.saturating_sub(shared.begun.elapsed());
        if left.is_zero() {
            tracing::error!(
                "shutdown step: [{}/{}] - timeout '{}' takes too long - giving up...",
                now.step.number(),
                Step::ALL.len(),
                now.step.name()
            );
            too_late(now.step, &now.timings, &shared.status);
            return;
        }
        current = shared
            .changed
            .wait_timeout(current, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::tests::status_in;

    #[test]
    fn everything_gets_less_in_a_short_stop() {
        let second = Duration::from_secs(1);
        let usual = Left::new(20 * second, DEADLINE);
        assert_eq!(usual.without(5 * second), 15 * second);
        let long = Left::new(20 * second, DEADLINE * 2);
        assert_eq!(long.share(5 * second), 5 * second);
        let short = Left::new(8 * second, DEADLINE / 15);
        assert_eq!(short.share(15 * second), second);
        assert_eq!(short.without(30 * second), 6 * second);
        assert_eq!(short.without(DEADLINE), Duration::ZERO);
    }

    #[test]
    fn a_shutdown_that_hangs_is_ended() {
        let dir = tempfile::tempdir().unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let timeline = Timeline::with_deadline(
            status_in(dir.path()),
            Duration::from_secs(1),
            move |step, timings, _| tell.send((step, timings.to_owned())).unwrap(),
        );
        let begun = timeline.step_begins(Step::RefuseWork);
        timeline.step_ends(Step::RefuseWork, begun);
        timeline.step_begins(Step::Contexts);
        let (step, timings) = told.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(step, Step::Contexts);
        assert!(timings.contains("#1 'disable maintenance"), "{timings}");
    }

    #[test]
    fn a_shutdown_in_time_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let timeline = Timeline::with_deadline(
            status_in(dir.path()),
            Duration::from_secs(60),
            move |_, _, _| tell.send(()).unwrap(),
        );
        timeline.gave_up(Step::Workers, "somebody");
        timeline.end();
        // the watcher ended, and its closure with it: else it tells of the deadline
        assert!(told.recv().is_err());
        let text = std::fs::read_to_string(dir.path().join("lib/status-netdata.json")).unwrap();
        let status: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(status["agent"]["status"], "exited");
        assert!(
            status["agent"]["shutdown"]["abandoned"]
                .as_str()
                .unwrap()
                .contains("somebody")
        );
    }
}
