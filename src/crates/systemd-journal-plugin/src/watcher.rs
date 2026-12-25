//! The thread that keeps `JournalFiles` current: it scans the directories at start and every five
//! minutes, and follows changes in between.

use crate::files::{JournalFiles, is_journal_file};
use notify::event::{EventKind, Flag, ModifyKind};
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

const RESCAN_EVERY: Duration = Duration::from_secs(5 * 60);
/// journald writes often: the changes of this time are handled together.
const COLLECT_CHANGES_FOR: Duration = Duration::from_millis(250);

#[derive(Debug)]
enum Signal {
    FileSystem(notify::Result<Event>),
    DirectoriesChanged,
}

/// Tells the thread that the list of directories is another one.
#[derive(Clone)]
pub(crate) struct WatcherHandle(Sender<Signal>);

impl WatcherHandle {
    pub(crate) fn directories_changed(&self) {
        // The thread ends only with the plugin.
        let _ = self.0.send(Signal::DirectoriesChanged);
    }
}

pub(crate) fn start(files: Arc<JournalFiles>) -> std::io::Result<WatcherHandle> {
    let (sender, receiver) = mpsc::channel();
    let handle = WatcherHandle(sender.clone());
    std::thread::Builder::new()
        .name("journal-files".to_string())
        .spawn(move || Watcher::new(files, sender).run(&receiver))?;
    Ok(handle)
}

struct Watcher {
    files: Arc<JournalFiles>,
    watches: Watches,
    changed: BTreeSet<PathBuf>,
    changes_since: Option<Instant>,
    last_scan: Option<Instant>,
}

/// Without watches the files are still found, by the scan every few minutes.
struct Watches {
    sender: Sender<Signal>,
    watcher: Option<RecommendedWatcher>,
    directories: HashSet<PathBuf>,
    has_failed: bool,
}

impl Watcher {
    fn new(files: Arc<JournalFiles>, sender: Sender<Signal>) -> Self {
        Self {
            files,
            watches: Watches {
                watcher: new_watcher(&sender),
                sender,
                directories: HashSet::new(),
                has_failed: false,
            },
            changed: BTreeSet::new(),
            changes_since: None,
            last_scan: None,
        }
    }

    fn run(mut self, signals: &Receiver<Signal>) {
        loop {
            let now = Instant::now();
            if self.last_scan.is_none_or(|last| now >= last + RESCAN_EVERY) {
                self.rescan();
            }
            if self
                .changes_since
                .is_some_and(|since| now >= since + COLLECT_CHANGES_FOR)
            {
                self.apply_changes();
            }

            let next_scan = self.last_scan.map_or(now, |last| last + RESCAN_EVERY);
            let next = self.changes_since.map_or(next_scan, |since| {
                next_scan.min(since + COLLECT_CHANGES_FOR)
            });
            match signals.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(signal) => self.receive(signal),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn receive(&mut self, signal: Signal) {
        match signal {
            Signal::DirectoriesChanged => {
                self.watches.reset();
                self.last_scan = None;
            }
            Signal::FileSystem(Err(err)) => {
                tracing::warn!("error while watching the journal directories: {err}");
                self.last_scan = None;
            }
            // Events were lost.
            Signal::FileSystem(Ok(event)) if event.attrs.flag() == Some(Flag::Rescan) => {
                self.last_scan = None;
            }
            Signal::FileSystem(Ok(event)) => {
                if matches!(
                    event.kind,
                    EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_))
                ) {
                    return;
                }
                if !event.paths.is_empty() {
                    self.changes_since.get_or_insert_with(Instant::now);
                    self.changed.extend(event.paths);
                }
            }
        }
    }

    fn rescan(&mut self) {
        self.changed.clear();
        self.changes_since = None;
        let mut found = HashSet::new();
        self.files.rescan(&mut |directory| {
            self.watches.add(directory);
            found.insert(directory.to_path_buf());
        });
        self.watches.directories = found;
        self.last_scan = Some(Instant::now());
    }

    fn apply_changes(&mut self) {
        self.changes_since = None;
        for path in std::mem::take(&mut self.changed) {
            match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_dir() => {
                    // Its own changes come too, as changes of the files in it.
                    if !self.watches.directories.contains(&path) {
                        self.files
                            .add_directory(&path, &mut |directory| self.watches.add(directory));
                    }
                }
                Ok(_) if is_journal_file(&path) => self.files.update(&path),
                Ok(_) => {}
                Err(_) => {
                    let was_directory = self.watches.forget(&path);
                    let had_files = self.files.remove(&path);
                    // It may have been a link to a directory, whose files have other paths.
                    if was_directory || (!had_files && !is_journal_file(&path)) {
                        self.last_scan = None;
                    }
                }
            }
        }
    }
}

impl Watches {
    fn add(&mut self, directory: &Path) {
        let Some(watcher) = &mut self.watcher else {
            return;
        };
        if self.directories.contains(directory) {
            return;
        }
        match watcher.watch(directory, RecursiveMode::NonRecursive) {
            Ok(()) => {
                self.directories.insert(directory.to_path_buf());
            }
            Err(err) if !self.has_failed => {
                self.has_failed = true;
                tracing::warn!(
                    "cannot watch '{}', new entries may be found late: {err}",
                    directory.display()
                );
            }
            Err(_) => {}
        }
    }

    /// The system drops the watches of deleted directories itself.
    fn forget(&mut self, directory: &Path) -> bool {
        let before = self.directories.len();
        self.directories.retain(|path| !path.starts_with(directory));
        before != self.directories.len()
    }

    fn reset(&mut self) {
        self.watcher = new_watcher(&self.sender);
        self.directories.clear();
        self.has_failed = false;
    }
}

fn new_watcher(sender: &Sender<Signal>) -> Option<RecommendedWatcher> {
    let sender = sender.clone();
    let watcher = notify::recommended_watcher(move |event| {
        let _ = sender.send(Signal::FileSystem(event));
    });
    match watcher {
        Ok(watcher) => Some(watcher),
        Err(err) => {
            tracing::warn!("cannot watch the journal directories: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::write_journal;
    use std::os::unix::fs::symlink;

    fn eventually(what: &str, check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn changes_are_followed_without_a_rescan() {
        let root = tempfile::tempdir().unwrap();
        let journals = root.path().join("journal");
        std::fs::create_dir(&journals).unwrap();
        let files = Arc::new(JournalFiles::new(None));
        files.set_directories(vec![journals.clone()]);
        let handle = start(Arc::clone(&files)).unwrap();

        // A directory that comes with files in it.
        let first = journals.join("machine/system.journal");
        write_journal(&first, 1, &[1_700_000_000]);
        eventually("new directory", || files.paths() == [first.clone()]);

        let nested = journals.join("machine/deeper/still/user-1.journal");
        write_journal(&nested, 1, &[1_700_000_000]);
        eventually("nested directory", || files.paths().len() == 2);

        std::fs::rename(&first, first.with_file_name("renamed.journal")).unwrap();
        eventually("rename", || {
            files
                .paths()
                .contains(&first.with_file_name("renamed.journal"))
                && !files.paths().contains(&first)
        });

        // Files of a linked directory go away with the link.
        let elsewhere = root.path().join("elsewhere");
        write_journal(&elsewhere.join("linked.journal"), 1, &[1_700_000_000]);
        symlink(&elsewhere, journals.join("link")).unwrap();
        eventually("link", || files.paths().len() == 3);
        std::fs::remove_file(journals.join("link")).unwrap();
        eventually("removed link", || files.paths().len() == 2);

        std::fs::remove_dir_all(journals.join("machine")).unwrap();
        eventually("removed directory", || files.paths().is_empty());

        // The same directory again.
        write_journal(&first, 1, &[1_700_000_000]);
        eventually("directory again", || files.paths() == [first.clone()]);

        files.set_directories(vec![elsewhere.clone()]);
        handle.directories_changed();
        eventually("other directories", || {
            files.paths() == [elsewhere.join("linked.journal")]
        });
    }
}
