// SPDX-License-Identifier: GPL-3.0-or-later
//! `stat` and `statvfs` of mount points. On a network filesystem whose server is gone they do not return, so each call
//! runs on a helper thread, which is left behind when it takes too long.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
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

type Job = Box<dyn FnOnce(&dyn Filesystems) + Send>;

/// An answer, and how long the call took.
pub(super) type Answer<T> = Option<(T, Duration)>;

pub(super) struct Prober {
    filesystems: Arc<dyn Filesystems>,
    /// After this a call is given up.
    patience: Duration,
    worker: Option<mpsc::Sender<Job>>,
    /// Calls that were given up, and whether they have returned since. A path is not asked again while one hangs.
    hanging: HashMap<PathBuf, Arc<AtomicBool>>,
}

impl Prober {
    pub fn new(filesystems: Arc<dyn Filesystems>, patience: Duration) -> Self {
        Self {
            filesystems,
            patience,
            worker: None,
            hanging: HashMap::new(),
        }
    }

    fn worker(&mut self) -> Option<&mpsc::Sender<Job>> {
        if self.worker.is_none() {
            let (jobs, queue) = mpsc::channel::<Job>();
            let filesystems = self.filesystems.clone();
            let thread = std::thread::Builder::new().name("P[diskspace fs]".into());
            // it ends when its sender is gone, and is not waited for: it may hang
            let spawned =
                thread.spawn(move || queue.into_iter().for_each(|job| job(&*filesystems)));
            match spawned {
                Ok(_) => self.worker = Some(jobs),
                Err(error) => tracing::error!("cannot start a thread: {error}"),
            }
        }
        self.worker.as_ref()
    }

    /// None when it hangs.
    pub fn call<T: Send + 'static>(
        &mut self,
        path: &Path,
        call: impl FnOnce(&dyn Filesystems, &Path) -> T + Send + 'static,
    ) -> Answer<T> {
        if let Some(done) = self.hanging.get(path) {
            if !done.load(Relaxed) {
                return None;
            }
            self.hanging.remove(path);
        }
        let (answer, wait) = mpsc::sync_channel(1);
        let done = Arc::new(AtomicBool::new(false));
        let (path_, done_) = (path.to_owned(), done.clone());
        let job: Job = Box::new(move |filesystems| {
            let start = Instant::now();
            let result = call(filesystems, &path_);
            done_.store(true, Relaxed);
            let _ = answer.send((result, start.elapsed()));
        });
        self.worker()?.send(job).ok()?;
        let answered = wait.recv_timeout(self.patience).ok();
        if answered.is_none() {
            tracing::error!(
                "'{}' does not answer; it is left alone until it does",
                path.display()
            );
            self.worker = None;
            self.hanging.insert(path.to_owned(), done);
        }
        answered
    }
}
