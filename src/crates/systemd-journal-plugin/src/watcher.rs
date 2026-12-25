//! The thread that keeps `JournalFiles` current: it scans the directories at start and every five
//! minutes, and follows changes in between.
//!
//! It uses inotify itself because it must know when the system drops a watch, which happens when a
//! directory is deleted or its file system is unmounted. Then it scans and watches again.

use crate::files::{JournalFiles, is_journal_file};
use inotify::{EventMask, Inotify, WatchDescriptor, WatchMask};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

const RESCAN_EVERY: Duration = Duration::from_secs(5 * 60);
/// journald writes often: the changes of this time are handled together.
const COLLECT_CHANGES_FOR: Duration = Duration::from_millis(250);
/// Scans that changes ask for take at most one part in this many of the time.
const SCAN_TIME_SHARE: u32 = 5;
/// When the thread is busy, more changes wait in the kernel, which limits their number.
const WAITING_SIGNALS: usize = 1024;

#[derive(Debug)]
enum Signal {
    Changed(Change),
    /// Look at the flag of `WatcherHandle`.
    DirectoriesChanged,
}

#[derive(Debug)]
struct Change {
    watch: WatchDescriptor,
    mask: EventMask,
    name: Option<OsString>,
}

/// Tells the thread that the list of directories is another one.
#[derive(Clone)]
pub(crate) struct WatcherHandle {
    have_directories_changed: Arc<AtomicBool>,
    signals: SyncSender<Signal>,
}

impl WatcherHandle {
    pub(crate) fn directories_changed(&self) {
        self.have_directories_changed.store(true, Ordering::Release);
        // When there is no room for the signal, others wake the thread up.
        let _ = self.signals.try_send(Signal::DirectoriesChanged);
    }
}

pub(crate) fn start(files: Arc<JournalFiles>) -> std::io::Result<WatcherHandle> {
    let (signals, receiver) = mpsc::sync_channel(WAITING_SIGNALS);
    let handle = WatcherHandle {
        have_directories_changed: Arc::default(),
        signals: signals.clone(),
    };
    let have_directories_changed = Arc::clone(&handle.have_directories_changed);
    std::thread::Builder::new()
        .name("journal-files".to_string())
        .spawn(move || {
            let _guard = ExitOnPanic;
            Watcher::new(files, have_directories_changed, signals).run(&receiver)
        })?;
    Ok(handle)
}

/// Without its watcher the plugin would answer from an old list of files forever. The Agent
/// starts a plugin that exits again.
struct ExitOnPanic;

impl Drop for ExitOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::process::exit(1);
        }
    }
}

struct Watcher {
    files: Arc<JournalFiles>,
    have_directories_changed: Arc<AtomicBool>,
    watches: Watches,
    /// The symbolic links that the last scan followed.
    links: HashSet<PathBuf>,
    changed: BTreeSet<PathBuf>,
    changes_since: Option<Instant>,
    scan_wanted_since: Option<Instant>,
    last_scan: Option<LastScan>,
}

struct LastScan {
    ended: Instant,
    took: Duration,
}

/// Without watches the files are still found, by the scan every few minutes.
struct Watches {
    inotify: Option<inotify::Watches>,
    directories: HashMap<WatchDescriptor, PathBuf>,
    has_failed: bool,
}

impl Watcher {
    fn new(
        files: Arc<JournalFiles>,
        have_directories_changed: Arc<AtomicBool>,
        signals: SyncSender<Signal>,
    ) -> Self {
        let inotify = match read_changes(signals) {
            Ok(watches) => Some(watches),
            Err(err) => {
                tracing::warn!("cannot watch the journal directories: {err}");
                None
            }
        };
        Self {
            files,
            have_directories_changed,
            watches: Watches {
                inotify,
                directories: HashMap::new(),
                has_failed: false,
            },
            links: HashSet::new(),
            changed: BTreeSet::new(),
            changes_since: None,
            scan_wanted_since: None,
            last_scan: None,
        }
    }

    fn run(mut self, signals: &Receiver<Signal>) {
        loop {
            if self.have_directories_changed.swap(false, Ordering::Acquire) {
                self.last_scan = None;
            }
            let now = Instant::now();
            if self.next_scan().is_none_or(|next| now >= next) {
                self.rescan();
            }
            let next_changes = self.changes_since.map(|since| since + COLLECT_CHANGES_FOR);
            if next_changes.is_some_and(|next| now >= next) {
                self.apply_changes();
                continue;
            }

            let next = [self.next_scan(), next_changes].into_iter().flatten().min();
            let wait = next.map_or(RESCAN_EVERY, |next| {
                next.saturating_duration_since(Instant::now())
            });
            match signals.recv_timeout(wait) {
                Ok(Signal::Changed(change)) => self.receive(change),
                Ok(Signal::DirectoriesChanged) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// `None`: at once.
    fn next_scan(&self) -> Option<Instant> {
        let last = self.last_scan.as_ref()?;
        Some(match self.scan_wanted_since {
            Some(since) => {
                (since + COLLECT_CHANGES_FOR).max(last.ended + last.took * (SCAN_TIME_SHARE - 1))
            }
            None => last.ended + RESCAN_EVERY,
        })
    }

    fn want_scan(&mut self) {
        self.scan_wanted_since.get_or_insert_with(Instant::now);
    }

    fn receive(&mut self, change: Change) {
        // Changes were lost.
        if change.mask.contains(EventMask::Q_OVERFLOW) {
            self.want_scan();
            return;
        }
        let Some(directory) = self.watches.directories.get(&change.watch) else {
            return;
        };
        if change.mask.contains(EventMask::IGNORED) {
            self.watches.directories.remove(&change.watch);
            self.want_scan();
            return;
        }
        let Some(name) = change.name else {
            // The directory has another path now.
            if change.mask.contains(EventMask::MOVE_SELF) {
                self.want_scan();
            }
            return;
        };
        let path = directory.join(name);
        if change.mask.contains(EventMask::ISDIR) || self.links.contains(&path) {
            self.want_scan();
            return;
        }
        // Any new name may be a link to a directory.
        let is_new = change
            .mask
            .intersects(EventMask::CREATE | EventMask::MOVED_TO);
        if is_new || is_journal_file(&path) {
            self.changed.insert(path);
            self.changes_since.get_or_insert_with(Instant::now);
        }
    }

    fn rescan(&mut self) {
        self.changed.clear();
        self.changes_since = None;
        self.scan_wanted_since = None;
        let started = Instant::now();
        let mut watched = HashSet::new();
        self.links = self
            .files
            .rescan(&mut |directory| watched.extend(self.watches.add(directory)));
        self.watches.keep(&watched);
        self.last_scan = Some(LastScan {
            ended: Instant::now(),
            took: started.elapsed(),
        });
    }

    fn apply_changes(&mut self) {
        self.changes_since = None;
        for path in std::mem::take(&mut self.changed) {
            match std::fs::symlink_metadata(&path) {
                // A scan finds out whether another path leads to the same files.
                Ok(metadata) if metadata.is_symlink() => self.want_scan(),
                Ok(_) if is_journal_file(&path) => self.files.update(&path),
                Ok(_) => {}
                Err(_) => {
                    self.files.remove(&path);
                }
            }
        }
    }
}

impl Watches {
    /// Watches a directory, or changes the path of the watch that it has.
    fn add(&mut self, directory: &Path) -> Option<WatchDescriptor> {
        let mask = WatchMask::CREATE
            | WatchMask::MODIFY
            | WatchMask::ATTRIB
            | WatchMask::DELETE
            | WatchMask::MOVED_FROM
            | WatchMask::MOVED_TO
            | WatchMask::MOVE_SELF
            | WatchMask::ONLYDIR;
        match self.inotify.as_mut()?.add(directory, mask) {
            Ok(watch) => {
                self.directories
                    .insert(watch.clone(), directory.to_path_buf());
                Some(watch)
            }
            Err(err) => {
                if !std::mem::replace(&mut self.has_failed, true) {
                    tracing::warn!(
                        "cannot watch '{}', new entries may be found late: {err}",
                        directory.display()
                    );
                }
                None
            }
        }
    }

    /// Drops the watches of all other directories.
    fn keep(&mut self, watched: &HashSet<WatchDescriptor>) {
        let Some(inotify) = &mut self.inotify else {
            return;
        };
        self.directories.retain(|watch, _| {
            let keep = watched.contains(watch);
            if !keep {
                // It fails when the system has dropped the watch already.
                let _ = inotify.remove(watch.clone());
            }
            keep
        });
    }
}

/// Starts the thread that reads the changes of all watches.
fn read_changes(signals: SyncSender<Signal>) -> std::io::Result<inotify::Watches> {
    let mut inotify = Inotify::init()?;
    let watches = inotify.watches();
    std::thread::Builder::new()
        .name("journal-changes".to_string())
        .spawn(move || {
            let _guard = ExitOnPanic;
            let mut buffer = [0u8; 16 * 1024];
            loop {
                let events = match inotify.read_events_blocking(&mut buffer) {
                    Ok(events) => events,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        tracing::warn!("cannot read changes of the journal directories: {err}");
                        return;
                    }
                };
                for event in events {
                    let change = Change {
                        watch: event.wd,
                        mask: event.mask,
                        name: event.name.map(OsString::from),
                    };
                    if signals.send(Signal::Changed(change)).is_err() {
                        return;
                    }
                }
            }
        })?;
    Ok(watches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::{make_fifo, write_journal};
    use std::os::unix::fs::symlink;

    fn eventually(what: &str, check: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !check() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn follow(journals: &Path) -> (Arc<JournalFiles>, WatcherHandle) {
        let files = Arc::new(JournalFiles::new(None));
        files.set_directories(vec![journals.to_path_buf()]);
        let handle = start(Arc::clone(&files)).unwrap();
        (files, handle)
    }

    #[test]
    fn a_directory_that_is_replaced_is_watched_again() {
        let root = tempfile::tempdir().unwrap();
        let machine = root.path().join("machine");
        write_journal(&machine.join("system.journal"), 1, &[1_700_000_000]);
        let (files, _handle) = follow(root.path());
        eventually("first scan", || files.paths().len() == 1);

        std::fs::remove_dir_all(&machine).unwrap();
        std::fs::create_dir(&machine).unwrap();
        eventually("removed file", || files.paths().is_empty());
        std::thread::sleep(Duration::from_secs(1));
        write_journal(&machine.join("user-1.journal"), 1, &[1_700_000_000]);
        eventually("file in the new directory", || files.paths().len() == 1);

        std::fs::rename(&machine, root.path().join("old")).unwrap();
        std::fs::create_dir(&machine).unwrap();
        let moved = root.path().join("old/user-1.journal");
        eventually("moved directory", || files.paths() == [moved.clone()]);
        write_journal(&machine.join("user-2.journal"), 1, &[1_700_000_000]);
        write_journal(&root.path().join("old/user-3.journal"), 1, &[1_700_000_000]);
        eventually("files in both", || files.paths().len() == 3);
    }

    #[test]
    fn links_and_fifos_do_not_add_files() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join("machine/system.journal");
        write_journal(&journal, 1, &[1_700_000_000]);
        let (files, _handle) = follow(root.path());
        eventually("first scan", || files.paths().len() == 1);

        make_fifo(&root.path().join("machine/fifo.journal"));
        symlink(root.path().join("machine"), root.path().join("link")).unwrap();
        symlink(&journal, root.path().join("link.journal")).unwrap();
        write_journal(&root.path().join("last.journal"), 1, &[1_700_000_000]);
        let last = root.path().join("last.journal");
        eventually("last file", || files.paths().contains(&last));
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(files.paths(), [last, journal]);
    }

    #[test]
    fn other_files_do_not_cause_scans() {
        let root = tempfile::tempdir().unwrap();
        let files = Arc::new(JournalFiles::new(None));
        files.set_directories(vec![root.path().to_path_buf()]);
        let (sender, _receiver) = mpsc::sync_channel(1);
        let mut watcher = Watcher::new(files, Arc::default(), sender);
        watcher.rescan();
        let watch = watcher.watches.directories.keys().next().unwrap().clone();
        let change = |mask, name: &str| Change {
            watch: watch.clone(),
            mask,
            name: Some(name.into()),
        };
        for mask in [EventMask::CREATE, EventMask::MODIFY, EventMask::DELETE] {
            watcher.receive(change(mask, "gone.tmp"));
            watcher.apply_changes();
        }
        assert!(watcher.scan_wanted_since.is_none());
        watcher.receive(change(EventMask::CREATE | EventMask::ISDIR, "machine"));
        assert!(watcher.scan_wanted_since.is_some());
    }

    #[test]
    fn changes_are_followed_without_a_rescan() {
        let root = tempfile::tempdir().unwrap();
        let journals = root.path().join("journal");
        std::fs::create_dir(&journals).unwrap();
        let (files, handle) = follow(&journals);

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
