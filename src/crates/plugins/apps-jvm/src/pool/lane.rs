// SPDX-License-Identifier: GPL-3.0-or-later
//! One lane: a thread that takes JVMs from the queue and has its reader process read them.

use std::os::fd::AsFd;
use std::process::Child;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::perfdata::Reading;
use crate::source::{self, Owner};

use super::reader::{Reader, StartFailure};
use super::{Activity, Failures, Finished, LaneView, Miss, ReaderState, Shared, State};

const FIRST_PAUSE: Duration = Duration::from_millis(100);
const LONGEST_PAUSE: Duration = Duration::from_secs(5);
/// How often a killed reader that has not ended is looked at.
const REAP_EVERY: Duration = Duration::from_millis(20);

pub(super) struct Lane {
    index: usize,
    shared: Arc<Shared>,
    reader: Option<Reader>,
    /// A killed reader that has not ended yet.
    dying: Option<Child>,
    retry_at: Instant,
    pause: Duration,
}

impl Lane {
    pub(super) fn new(index: usize, shared: Arc<Shared>) -> Lane {
        Lane {
            index,
            shared,
            reader: None,
            dying: None,
            retry_at: Instant::now(),
            pause: FIRST_PAUSE,
        }
    }

    pub(super) fn run(mut self) {
        while let Some(owner) = self.next_job() {
            let outcome = self.read(owner);
            let done = Finished {
                owner,
                outcome,
                read: Instant::now(),
                wall: SystemTime::now(),
            };
            let next = self.after_job(owner);
            let mut state = self.shared.lock();
            state.finished.push(done);
            self.show(&mut state, next);
        }
        self.end_reader();
    }

    /// Tells the others what this lane is at.
    fn show(&self, state: &mut State, activity: Activity) {
        if let Some(lane) = state.lanes.get_mut(self.index) {
            *lane = LaneView {
                activity,
                has_reader: self.reader.is_some(),
            };
        }
    }

    fn after_job(&self, owner: Owner) -> Activity {
        if self.dying.is_some() {
            Activity::Dying(Some(owner))
        } else if self.retry_at > Instant::now() {
            Activity::Resting(self.retry_at)
        } else {
            Activity::Idle
        }
    }

    fn next_job(&mut self) -> Option<Owner> {
        let shared = Arc::clone(&self.shared);
        let mut state = shared.lock();
        loop {
            if state.stop {
                return None;
            }
            let now = Instant::now();
            let wait = if let Some(child) = &mut self.dying {
                if matches!(child.try_wait(), Ok(None)) {
                    Some(REAP_EVERY)
                } else {
                    self.dying = None;
                    continue;
                }
            } else if self.retry_at > now {
                self.show(&mut state, Activity::Resting(self.retry_at));
                Some(self.retry_at - now)
            } else if state.sleep && self.reader.is_some() {
                drop(state);
                self.end_reader();
                self.pause = FIRST_PAUSE;
                state = shared.lock();
                let next = self
                    .dying
                    .as_ref()
                    .map_or(Activity::Idle, |_| Activity::Dying(None));
                self.show(&mut state, next);
                continue;
            } else if let Some(owner) = state.queue.pop_front() {
                self.show(&mut state, Activity::Reading(owner, now));
                return Some(owner);
            } else {
                self.show(&mut state, Activity::Idle);
                None
            };
            state = match wait {
                Some(wait) => {
                    shared
                        .wake
                        .wait_timeout(state, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    fn end_reader(&mut self) {
        if let Some(reader) = self.reader.take() {
            self.dying = reader.end();
        }
    }

    /// Gives the reader up after a failure.
    fn lose(&mut self, count: impl FnOnce(&mut Failures), state_then: ReaderState) {
        self.end_reader();
        self.retry_at = Instant::now() + self.pause;
        self.pause = (self.pause * 2).min(LONGEST_PAUSE);
        let mut state = self.shared.lock();
        count(&mut state.failures);
        state.lost = Some(state_then);
        if let Some(lane) = state.lanes.get_mut(self.index) {
            lane.has_reader = false;
        }
    }

    fn ensure_reader(&mut self) -> Result<(), Miss> {
        if self.reader.is_some() {
            return Ok(());
        }
        match Reader::start(&self.shared.program) {
            Ok(reader) => {
                self.reader = Some(reader);
                if let Some(lane) = self.shared.lock().lanes.get_mut(self.index) {
                    lane.has_reader = true;
                }
                Ok(())
            }
            Err((failure, child)) => {
                let state = match failure {
                    StartFailure::Incompatible => ReaderState::Incompatible,
                    StartFailure::Failed => ReaderState::Lost,
                };
                self.dying = child;
                self.lose(|f| f.startup += 1, state);
                Err(Miss::ReaderExited)
            }
        }
    }

    fn read(&mut self, owner: Owner) -> Result<Reading, Miss> {
        self.ensure_reader()?;
        let source = source::open(&self.shared.proc_root, owner).map_err(Miss::Source)?;
        let Some(reader) = &mut self.reader else {
            return Err(Miss::ReaderExited);
        };
        let outcome = match reader.read(source.file.as_fd()) {
            Ok(outcome) => outcome,
            Err(miss) => {
                let count: fn(&mut Failures) = match miss {
                    Miss::TimedOut => |f| f.timeouts += 1,
                    Miss::ReaderExited => |f| f.exits += 1,
                    Miss::BadReply => |f| f.invalid_replies += 1,
                    _ => |f| f.transport += 1,
                };
                self.lose(count, ReaderState::Lost);
                return Err(miss);
            }
        };
        self.pause = FIRST_PAUSE;
        // the reader saw some file; make sure it is still the one of this process
        source.verify(owner).map_err(Miss::Source)?;
        outcome.map_err(Miss::Decode)
    }
}
