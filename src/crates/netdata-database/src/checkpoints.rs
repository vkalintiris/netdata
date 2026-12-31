// SPDX-License-Identifier: GPL-3.0-or-later
//! Copies the log of a file, its WAL, into the file. A thread of its own does it, so that who writes does not wait for the disk.
//!
//! The log begins anew only when all of it is copied and a write comes after that. While somebody writes without a pause the thread
//! is never done. So from some size on who writes much waits for it, without its turn, and from a larger one on all copy.
use crate::{
    connection::{File, Writer},
    database::turn,
    failure::Failure,
    loose, settings, told,
};
use rusqlite::InterruptHandle;
use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// As SQLite's own default.
const PAGES: i64 = 1000;

/// From here on [`Checkpoints::wait`] waits.
const WAIT_BYTES: i64 = 64 << 20;

/// From here on who writes copies too.
const BY_WRITERS_BYTES: i64 = 2 * WAIT_BYTES;

pub(crate) struct Checkpoints {
    state: Mutex<State>,
    has_changed: Condvar,
    page_size: i64,
    /// The size of the log at the last commit.
    pages: AtomicI64,
    /// The same, when who wrote copied it.
    copied_by_writers: AtomicI64,
    interrupt: InterruptHandle,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

#[derive(Default)]
struct State {
    /// How often somebody asked for a checkpoint.
    asked: u64,
    /// Up to which of these the log is copied.
    done: u64,
    ends: bool,
}

impl Checkpoints {
    /// `None` when the file has no log.
    pub(crate) fn start(file: &Arc<File>) -> Result<Option<Arc<Self>>, Failure> {
        let writer = file.write()?;
        if !writer.has_wal()? {
            return Ok(None);
        }
        let work = writer.work();
        // the user may have chosen that nothing waits for the disk
        work.run_once(&format!(
            "PRAGMA synchronous={}",
            settings::get().synchronous
        ))?;
        let mut page_size = 0;
        work.each("PRAGMA page_size", [], |row| {
            page_size = loose::integer(row, 0);
            true
        })?;
        drop(work);
        let checkpoints = Arc::new(Self {
            state: Mutex::default(),
            has_changed: Condvar::new(),
            page_size,
            pages: AtomicI64::new(0),
            copied_by_writers: AtomicI64::new(0),
            interrupt: writer.interrupt(),
            thread: Mutex::default(),
        });
        let its = Arc::clone(&checkpoints);
        let started = thread::Builder::new()
            .name("CHECKPOINT".into())
            .spawn(move || its.run(&writer));
        match started {
            Ok(thread) => *turn(&checkpoints.thread) = Some(thread),
            Err(error) => {
                let name = file.name();
                told::error(&format!(
                    "SQL: {name}: no thread for its checkpoints: {error}"
                ));
                return Err(Failure::Failed);
            }
        }
        Ok(Some(checkpoints))
    }

    fn run(&self, writer: &Writer) {
        let mut state = turn(&self.state);
        loop {
            state = self
                .has_changed
                .wait_while(state, |state| state.asked == state.done && !state.ends)
                .unwrap_or_else(PoisonError::into_inner);
            if state.ends {
                return;
            }
            let asked = state.asked;
            drop(state);
            // the log of the Agent has what does not work; when a writer copies now, there is nothing to do
            let _ = writer.work().run("PRAGMA wal_checkpoint(PASSIVE)", []);
            state = turn(&self.state);
            state.done = asked;
            self.has_changed.notify_all();
        }
    }

    /// Has the thread copy the log soon.
    pub(crate) fn ask(&self) {
        self.ask_with(&mut turn(&self.state));
    }

    fn ask_with(&self, state: &mut State) {
        state.asked += 1;
        self.has_changed.notify_all();
    }

    /// For who writes much, before a turn: waits while the log is long and the thread copies.
    pub(crate) fn wait(&self) {
        if self.pages.load(Ordering::Relaxed) * self.page_size < WAIT_BYTES {
            return;
        }
        let mut state = turn(&self.state);
        self.ask_with(&mut state);
        // only this one: while somebody reads an old state it cannot copy all
        let asked = state.asked;
        let _until = self
            .has_changed
            .wait_while(state, |state| state.done < asked && !state.ends);
    }

    /// Comes after each commit, from who has the turn. `pages`: the size of the log. Returns whether the one that wrote has to copy it.
    pub(crate) fn committed(&self, pages: i64) -> bool {
        self.pages.store(pages, Ordering::Relaxed);
        if pages * self.page_size < BY_WRITERS_BYTES {
            self.copied_by_writers.store(0, Ordering::Relaxed);
            if pages >= PAGES {
                self.ask();
            }
            return false;
        }
        // the thread is not asked any more: it would keep the writers from it
        if pages - self.copied_by_writers.load(Ordering::Relaxed) < PAGES {
            return false;
        }
        self.copied_by_writers.store(pages, Ordering::Relaxed);
        true
    }

    /// Has the thread end, also in the middle of a checkpoint. Nobody waits any more, this one neither.
    pub(crate) fn end(&self) {
        turn(&self.state).ends = true;
        self.has_changed.notify_all();
        self.interrupt.interrupt();
    }

    /// Ends the thread. Returns false when it needs longer than `patience`, because the disk keeps it.
    pub(crate) fn stop(&self, patience: Duration) -> bool {
        self.end();
        let Some(thread) = turn(&self.thread).take() else {
            return true;
        };
        let until = Instant::now() + patience;
        while !thread.is_finished() {
            if Instant::now() >= until {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
            // SQLite forgets one that comes right before a statement begins
            self.interrupt.interrupt();
        }
        let _ = thread.join();
        true
    }
}

#[cfg(test)]
mod tests;
