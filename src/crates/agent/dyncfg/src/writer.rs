// SPDX-License-Identifier: GPL-3.0-or-later
//! The thread that changes the files, one after the other in the order they were given. A disk that hangs holds up
//! the commands that save, and nothing else.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;

use tokio::runtime::Handle;

use crate::files::FileOp;

type Done = Box<dyn FnOnce(bool) + Send>;

/// What the thread gets: the change, and what waits for it.
type Job = (Option<FileOp>, Done);

pub(crate) struct Writer(Option<mpsc::Sender<Job>>);

/// A panic in what follows a write must not end the thread: later commands would never be answered.
fn run((op, done): Job) {
    let stored = op.is_none_or(FileOp::run);
    if catch_unwind(AssertUnwindSafe(|| done(stored))).is_err() {
        tracing::error!("DYNCFG: what follows a saved configuration panicked");
    }
}

impl Writer {
    pub(crate) fn start(runtime: Handle) -> Self {
        let (sender, jobs) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new()
            .name("DYNCFG_WRITE".to_string())
            .spawn(move || {
                // what follows a write may start tasks
                let _runtime = runtime.enter();
                jobs.into_iter().for_each(run);
            });
        match thread {
            Ok(_) => Self(Some(sender)),
            Err(e) => {
                tracing::error!("DYNCFG: no thread to save configurations: {e}");
                Self(None)
            }
        }
    }

    /// `done` gets whether the change is on the disk.
    pub(crate) fn submit(&self, op: FileOp, done: impl FnOnce(bool) + Send + 'static) {
        let job: Job = (Some(op), Box::new(done));
        let refused = match &self.0 {
            Some(sender) => sender.send(job).err().map(|e| e.0),
            None => Some(job),
        };
        // without the thread nothing is saved: the caller holds the lock of the state, which `done` takes
        if let Some((_, done)) = refused {
            let _ = std::thread::Builder::new().spawn(move || done(false));
        }
    }

    /// Holds the writer as a disk that hangs does, until the sender is used or dropped.
    #[cfg(test)]
    pub(crate) fn hang(&self) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel::<()>();
        if let Some(sender) = &self.0 {
            let done: Done = Box::new(move |_| {
                let _ = held.recv();
            });
            let _ = sender.send((None, done));
        }
        release
    }
}
