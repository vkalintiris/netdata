// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls that may hang, as `stat` and `statvfs` of a mount point whose server is gone: a helper thread makes them, and
//! whoever wants the answers only watches it.
//!
//! - One job is all the calls that one pass has, made in order. A handoff to another thread for each call would cost
//!   several times the call.
//! - The job says since when the helper is at its call. Who waits wakes when the job is done, or to see whether that call
//!   is older than it waits.
//! - A helper with such a call is left with it: it makes no further one, and another helper gets those that follow. The
//!   late answer stays in the job, for whoever kept the [`Call`].
//! - A helper that comes back is used again. There are never more than [`MAX_HELPERS`]; while all of them hang, nothing
//!   is asked, and each pass tries again.
//! - No thread waits for a helper to end, and none waits for an answer once the collectors stop.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    time::{Duration, Instant},
};

use crate::Stop;
use nd_base::lock;

/// The most threads that calls may hold, each of them in one call. Far more than the mounts of a server that is gone.
#[cfg(unix)]
pub(in crate::modules) const MAX_HELPERS: usize = 512;
/// How long a stop of the collectors may go unnoticed by who waits.
const LOOK: Duration = Duration::from_millis(100);

/// What `statvfs` says, in blocks of `block_size`.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::modules) struct Sizes {
    pub block_size: u64,
    pub blocks: u64,
    pub free: u64,
    /// Free for those who are not root.
    pub available: u64,
    pub files: u64,
    pub files_free: u64,
    pub files_available: u64,
}

#[cfg(unix)]
pub(in crate::modules) trait Filesystems: Send + Sync + 'static {
    fn is_dir(&self, path: &Path) -> io::Result<bool>;
    fn sizes(&self, path: &Path) -> io::Result<Sizes>;
}

#[cfg(unix)]
pub(in crate::modules) struct Kernel;

#[cfg(unix)]
impl Filesystems for Kernel {
    fn is_dir(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.is_dir())
    }
    fn sizes(&self, path: &Path) -> io::Result<Sizes> {
        sizes_of(path)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn sizes_of(path: &Path) -> io::Result<Sizes> {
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

/// `statvfs()` of macOS counts in 32 bits, which a large volume exceeds.
#[cfg(target_os = "macos")]
fn sizes_of(path: &Path) -> io::Result<Sizes> {
    let s = nix::sys::statfs::statfs(path)?;
    Ok(Sizes {
        block_size: u64::from(s.block_size()),
        blocks: s.blocks(),
        free: s.blocks_free(),
        available: s.blocks_available(),
        files: s.files(),
        files_free: s.files_free(),
        // nothing is kept for root
        files_available: s.files_free(),
    })
}

/// What is asked of a path. `F` is who answers.
pub(in crate::modules) type Ask<F, T> = fn(&F, &Path) -> io::Result<T>;

type Work = Box<dyn FnOnce() + Send>;

struct Job<T> {
    paths: Vec<PathBuf>,
    progress: Mutex<Progress<T>>,
    /// The helper makes no further call of this job.
    ended: Condvar,
    stop: Arc<Stop>,
}

struct Progress<T> {
    /// Of the first paths, with how long each call took. The call that runs is the next one.
    answers: Vec<Option<(io::Result<T>, Duration)>>,
    since: Instant,
    /// The helper is to end after the call it is at.
    left: bool,
}

impl<T> Job<T> {
    fn progress(&self) -> MutexGuard<'_, Progress<T>> {
        lock(&self.progress)
    }

    /// Sleeps until the helper ended, or for `time`, but not so long that a stop goes unnoticed.
    fn sleep<'a>(
        &self,
        progress: MutexGuard<'a, Progress<T>>,
        time: Duration,
    ) -> MutexGuard<'a, Progress<T>> {
        let woken = self.ended.wait_timeout(progress, time.min(LOOK));
        woken.unwrap_or_else(PoisonError::into_inner).0
    }

    /// The work of the helper. `free` puts it back among the idle ones, before who waits can see that it is done.
    fn run<F: ?Sized>(&self, answers: &F, ask: Ask<F, T>, free: impl FnOnce()) {
        let mut progress = self.progress();
        for path in &self.paths {
            let start = Instant::now();
            progress.since = start;
            drop(progress);
            let result = ask(answers, path);
            let taken = start.elapsed();
            progress = self.progress();
            progress.answers.push(Some((result, taken)));
            if progress.left {
                break;
            }
        }
        free();
        drop(progress);
        self.ended.notify_all();
    }
}

/// A call that was not answered in time.
pub(in crate::modules) struct Call<T> {
    job: Arc<Job<T>>,
    index: usize,
}

pub(in crate::modules) enum Wait<T> {
    /// The answer, and how long the call took.
    Done(io::Result<T>, Duration),
    /// Not yet; ask again later.
    Late(Call<T>),
    /// There is nothing to know: no thread was free for it, or the collectors stop.
    Unasked,
}

impl<T> Call<T> {
    /// With a time that has passed it does not wait.
    pub fn wait(self, until: Instant) -> Wait<T> {
        let mut progress = self.job.progress();
        loop {
            let answer = progress.answers.get_mut(self.index);
            if let Some((result, taken)) = answer.and_then(Option::take) {
                return Wait::Done(result, taken);
            }
            if self.job.stop.is_set() {
                return Wait::Unasked;
            }
            let patience = until.saturating_duration_since(Instant::now());
            if patience.is_zero() {
                drop(progress);
                return Wait::Late(self);
            }
            progress = self.job.sleep(progress, patience);
        }
    }
}

#[derive(Default)]
struct Helpers {
    idle: Vec<mpsc::Sender<Work>>,
    /// Those that are idle and those in a call.
    started: usize,
}

/// The helper threads, and who answers what they ask.
pub(in crate::modules) struct Prober<F: ?Sized> {
    asked: Arc<F>,
    stop: Arc<Stop>,
    limit: usize,
    helpers: Arc<Mutex<Helpers>>,
}

impl<F: ?Sized + Send + Sync + 'static> Prober<F> {
    pub fn new(asked: Arc<F>, stop: Arc<Stop>, limit: usize) -> Self {
        Self {
            asked,
            stop,
            limit,
            helpers: Arc::default(),
        }
    }

    /// An idle helper, or a new one.
    fn helper(&self) -> Option<mpsc::Sender<Work>> {
        let mut helpers = lock(&self.helpers);
        if let Some(idle) = helpers.idle.pop() {
            return Some(idle);
        }
        if helpers.started >= self.limit {
            return None;
        }
        let (work, queue) = mpsc::channel::<Work>();
        // the name of the thread it works for
        let name = std::thread::current()
            .name()
            .unwrap_or("P[calls]")
            .to_owned();
        let thread = std::thread::Builder::new().name(name);
        // it ends when its sender is gone, and is not waited for: it may hang
        match thread.spawn(move || queue.into_iter().for_each(|work| work())) {
            Ok(_) => {
                helpers.started += 1;
                Some(work)
            }
            Err(error) => {
                tracing::error!("cannot start a thread: {error}");
                None
            }
        }
    }

    /// Gives the calls to a helper. None when there is none for them.
    fn job<T: Send + 'static>(&self, paths: Vec<PathBuf>, ask: Ask<F, T>) -> Option<Arc<Job<T>>> {
        if self.stop.is_set() {
            return None;
        }
        let helper = self.helper()?;
        let job = Arc::new(Job {
            progress: Mutex::new(Progress {
                answers: Vec::with_capacity(paths.len()),
                since: Instant::now(),
                left: false,
            }),
            paths,
            ended: Condvar::new(),
            stop: self.stop.clone(),
        });
        let (asked, theirs) = (self.asked.clone(), job.clone());
        let (again, helpers) = (helper.clone(), Arc::downgrade(&self.helpers));
        let work: Work = Box::new(move || {
            theirs.run(&*asked, ask, || {
                if let Some(helpers) = helpers.upgrade() {
                    lock(&helpers).idle.push(again);
                }
            });
        });
        helper.send(work).ok()?;
        Some(job)
    }

    /// One call, to be waited for. None when there is no thread for it.
    pub fn call<T: Send + 'static>(&self, path: &Path, ask: Ask<F, T>) -> Option<Call<T>> {
        let job = self.job(vec![path.to_owned()], ask)?;
        Some(Call { job, index: 0 })
    }

    /// The calls of a pass, answered in the order of `paths`. None of them is waited for longer than `patience`.
    pub fn call_all<T: Send + 'static>(
        &self,
        mut paths: Vec<PathBuf>,
        ask: Ask<F, T>,
        patience: Duration,
    ) -> Vec<Wait<T>> {
        let mut all = Vec::with_capacity(paths.len());
        while !paths.is_empty() {
            let count = paths.len();
            let Some(job) = self.job(paths, ask) else {
                all.extend(std::iter::repeat_with(|| Wait::Unasked).take(count));
                break;
            };
            paths = self.watch(job, patience, &mut all);
        }
        all
    }

    /// Waits until the job is done, or its helper hangs or has to be left for the stop. Returns the paths that another
    /// job has to ask.
    fn watch<T>(
        &self,
        job: Arc<Job<T>>,
        patience: Duration,
        all: &mut Vec<Wait<T>>,
    ) -> Vec<PathBuf> {
        let count = job.paths.len();
        let mut progress = job.progress();
        while progress.answers.len() < count {
            let left = patience.saturating_sub(progress.since.elapsed());
            if left.is_zero() || self.stop.is_set() {
                progress.left = true;
                break;
            }
            progress = job.sleep(progress, left);
        }
        let index = progress.answers.len();
        all.extend(
            progress
                .answers
                .iter_mut()
                .map(|answer| match answer.take() {
                    Some((result, taken)) => Wait::Done(result, taken),
                    None => Wait::Unasked,
                }),
        );
        drop(progress);
        if index >= count {
            return Vec::new();
        }
        if self.stop.is_set() {
            all.extend((index..count).map(|_| Wait::Unasked));
            return Vec::new();
        }
        let rest = job.paths.get(index + 1..).unwrap_or_default().to_vec();
        all.push(Wait::Late(Call { job, index }));
        rest
    }

    #[cfg(test)]
    pub fn started(&self) -> usize {
        lock(&self.helpers).started
    }
}
