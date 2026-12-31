// SPDX-License-Identifier: GPL-3.0-or-later
//! The reader processes and the threads that feed them.
//!
//! Each of the two lanes is a thread with a reader of its own. Looking a file up and reading it
//! can hang (a file system of the watched process that does not answer), so the caller never
//! waits: it puts JVMs into one queue and takes what is finished. A lane that hangs keeps its one
//! job, and the other goes on. A reader that is late, dies or talks nonsense is killed and
//! replaced, after a growing pause.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::perfdata::{DecodeError, Reading};
use crate::program::ReaderProgram;
use crate::source::{Owner, SourceError};

mod lane;
mod reader;

use lane::Lane;

const LANES: usize = 2;
/// A job this old hangs: longer than a slow start and a slow read together.
const STUCK: Duration = Duration::from_millis(1500);

/// Why there is no reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    Source(SourceError),
    Decode(DecodeError),
    TimedOut,
    ReaderExited,
    Channel,
    BadReply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ReaderState {
    #[default]
    Offline,
    Online,
    Lost,
    Incompatible,
}

/// Failures of reader processes since the start, one for each reader given up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Failures {
    pub timeouts: u64,
    pub exits: u64,
    pub invalid_replies: u64,
    pub startup: u64,
    pub transport: u64,
}

/// A job that is done.
#[derive(Clone, Copy, Debug)]
pub struct Finished {
    pub owner: Owner,
    pub outcome: Result<Reading, Miss>,
    pub read: Instant,
    pub wall: SystemTime,
}

/// What a lane is at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Activity {
    #[default]
    Idle,
    Reading(Owner, Instant),
    /// Its reader was killed and has not ended: in a read that the kernel cannot interrupt. The
    /// lane takes nothing, and the JVM of that read is not given to the other one.
    Dying(Option<Owner>),
    /// Paused after a failure.
    Resting(Instant),
}

impl Activity {
    fn holds(self, owner: Owner) -> bool {
        matches!(self, Activity::Reading(o, _) | Activity::Dying(Some(o)) if o == owner)
    }

    fn stuck(self, now: Instant) -> bool {
        match self {
            Activity::Dying(_) => true,
            Activity::Reading(_, since) => now.saturating_duration_since(since) >= STUCK,
            Activity::Idle | Activity::Resting(_) => false,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct LaneView {
    activity: Activity,
    has_reader: bool,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Owner>,
    finished: Vec<Finished>,
    lanes: [LaneView; LANES],
    /// The first this many have a thread.
    started: usize,
    stop: bool,
    /// No JVM is left: end the readers.
    sleep: bool,
    failures: Failures,
    lost: Option<ReaderState>,
}

impl State {
    /// Takes the JVMs to read now. Those already waiting keep their place, so that one that was
    /// not reached comes before those read since.
    fn submit(&mut self, owners: &[Owner]) {
        self.sleep = false;
        self.queue.retain(|owner| owners.contains(owner));
        for &owner in owners {
            let taken = self.lanes.iter().any(|l| l.activity.holds(owner));
            if !taken && !self.queue.contains(&owner) {
                self.queue.push_back(owner);
            }
        }
    }

    /// This JVM's read hangs.
    fn hangs(&self, owner: Owner, now: Instant) -> bool {
        self.lanes
            .iter()
            .any(|l| l.activity.holds(owner) && l.activity.stuck(now))
    }

    fn reader(&self, now: Instant) -> ReaderState {
        if self.sleep {
            ReaderState::Offline
        } else if self.started > 0
            && self
                .lanes
                .iter()
                .take(self.started)
                .all(|l| l.activity.stuck(now))
        {
            ReaderState::Lost
        } else if self.lanes.iter().any(|l| l.has_reader) {
            ReaderState::Online
        } else {
            self.lost.unwrap_or_default()
        }
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    proc_root: PathBuf,
    program: ReaderProgram,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // the state is plain data that every change leaves whole
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Pool {
    shared: Arc<Shared>,
    /// Lanes started so far.
    lanes: usize,
}

impl Pool {
    pub fn new(proc_root: PathBuf, program: ReaderProgram) -> Pool {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            proc_root,
            program,
        });
        Pool { shared, lanes: 0 }
    }

    fn start(&mut self) {
        while self.lanes < LANES {
            let shared = Arc::clone(&self.shared);
            let index = self.lanes;
            let thread = std::thread::Builder::new().name(format!("jvm-reader-{index}"));
            if thread
                .spawn(move || Lane::new(index, shared).run())
                .is_err()
            {
                break;
            }
            self.lanes += 1;
            self.shared.lock().started = self.lanes;
        }
    }

    /// Puts the JVMs to read into the queue. Does not wait.
    pub fn submit(&mut self, owners: &[Owner]) {
        if owners.is_empty() {
            self.shared.lock().queue.clear();
            return;
        }
        self.start();
        self.shared.lock().submit(owners);
        self.shared.wake.notify_all();
    }

    /// What was finished since the last call.
    pub fn take(&self) -> Vec<Finished> {
        std::mem::take(&mut self.shared.lock().finished)
    }

    pub fn hangs(&self, owner: Owner) -> bool {
        self.shared.lock().hangs(owner, Instant::now())
    }

    /// Waits until nothing is queued or being read; false if that takes longer than `limit`.
    pub fn settle(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            let state = self.shared.lock();
            let reading = state
                .lanes
                .iter()
                .any(|l| matches!(l.activity, Activity::Reading(..)));
            if state.queue.is_empty() && !reading {
                return true;
            }
            drop(state);
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Ends the reader processes until the next [`Pool::submit`].
    pub fn sleep(&mut self) {
        let mut state = self.shared.lock();
        state.sleep = true;
        state.queue.clear();
        state.finished.clear();
        state.lost = None;
        drop(state);
        self.shared.wake.notify_all();
    }

    pub fn state(&self) -> (ReaderState, Failures) {
        let state = self.shared.lock();
        (state.reader(Instant::now()), state.failures)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
        // the lanes are not joined: one may hang in a file system, and the program must end
    }
}

#[cfg(test)]
mod tests;
