// SPDX-License-Identifier: GPL-3.0-or-later
//! `stat` and `statvfs` of mount points. On a network filesystem whose server is gone they do not return, so each call
//! runs on a thread of its own, and whoever asked can come back for the answer.

use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, PoisonError, mpsc},
    time::{Duration, Instant},
};

/// What `statvfs` says, in blocks of `block_size`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Sizes {
    pub block_size: u64,
    pub blocks: u64,
    pub free: u64,
    /// Free for those who are not root.
    pub available: u64,
    pub files: u64,
    pub files_free: u64,
    pub files_available: u64,
}

pub(super) trait Filesystems: Send + Sync + 'static {
    fn is_dir(&self, path: &Path) -> io::Result<bool>;
    fn sizes(&self, path: &Path) -> io::Result<Sizes>;
}

pub(super) struct Kernel;

impl Filesystems for Kernel {
    fn is_dir(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.is_dir())
    }
    fn sizes(&self, path: &Path) -> io::Result<Sizes> {
        let s = nix::sys::statvfs::statvfs(path)?;
        // as `df` does
        let block_size = match s.fragment_size() {
            0 => s.block_size(),
            size => size,
        };
        Ok(Sizes {
            block_size,
            blocks: s.blocks(),
            free: s.blocks_free(),
            available: s.blocks_available(),
            files: s.files(),
            files_free: s.files_free(),
            files_available: s.files_available(),
        })
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// A call that runs on a thread of its own.
pub(super) struct Call<T> {
    answer: mpsc::Receiver<(T, Duration)>,
}

pub(super) enum Wait<T> {
    /// The answer, and how long the call took.
    Done(T, Duration),
    /// Not yet; ask again later.
    Late(Call<T>),
    /// The thread ended without an answer.
    Lost,
}

impl<T> Call<T> {
    /// With a time that has passed it does not wait.
    pub fn wait(self, until: Instant) -> Wait<T> {
        let patience = until.saturating_duration_since(Instant::now());
        match self.answer.recv_timeout(patience) {
            Ok((result, taken)) => Wait::Done(result, taken),
            Err(mpsc::RecvTimeoutError::Timeout) => Wait::Late(self),
            Err(mpsc::RecvTimeoutError::Disconnected) => Wait::Lost,
        }
    }
}

/// The threads of the calls. One is used again when its call returned; one that hangs stays with its call.
pub(super) struct Prober {
    filesystems: Arc<dyn Filesystems>,
    idle: Arc<Mutex<Vec<mpsc::Sender<Job>>>>,
}

impl Prober {
    pub fn new(filesystems: Arc<dyn Filesystems>) -> Self {
        Self {
            filesystems,
            idle: Arc::default(),
        }
    }

    fn thread() -> Option<mpsc::Sender<Job>> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new().name("P[diskspace fs]".into());
        // it ends when its sender is gone, and is not waited for: it may hang
        match thread.spawn(move || queue.into_iter().for_each(|job| job())) {
            Ok(_) => Some(jobs),
            Err(error) => {
                tracing::error!("cannot start a thread: {error}");
                None
            }
        }
    }

    /// None when there is no thread for it.
    pub fn call<T: Send + 'static>(
        &self,
        path: &Path,
        call: impl FnOnce(&dyn Filesystems, &Path) -> T + Send + 'static,
    ) -> Option<Call<T>> {
        let idle = self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let thread = idle.or_else(Self::thread)?;
        let (sender, answer) = mpsc::sync_channel(1);
        let (filesystems, path) = (self.filesystems.clone(), path.to_owned());
        let (again, idle) = (thread.clone(), Arc::downgrade(&self.idle));
        let job: Job = Box::new(move || {
            let start = Instant::now();
            let result = call(&*filesystems, &path);
            let taken = start.elapsed();
            // before the answer, so that the next call finds it
            if let Some(idle) = idle.upgrade() {
                idle.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(again);
            }
            let _ = sender.send((result, taken));
        });
        thread.send(job).ok()?;
        Some(Call { answer })
    }
}
