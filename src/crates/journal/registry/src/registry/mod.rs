//! Journal file registry with monitoring and metadata tracking
//!
//! This module provides the complete infrastructure for tracking journal files,
//! including file system monitoring, metadata management, and file collection.

pub mod error;
pub use error::RegistryError;

use crate::registry::error::Result;
use crate::repository::{MAX_SCAN_DEPTH, Repository as BaseRepository, scan_journal_tree};
use crate::{File, FileIdentity, FileInfo, TimeRange};
use journal_common::Seconds;
use journal_common::collections::{HashMap, HashSet};
use notify::{
    Event,
    event::{EventKind, ModifyKind, RenameMode},
};
use parking_lot::RwLock;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tracing::{error, info, trace, warn};

mod monitor;
pub use monitor::Monitor;

// ============================================================================
// Repository with Metadata
// ============================================================================

/// Repository that tracks journal files with metadata
///
/// This wraps the base repository and automatically maintains time range metadata
/// for each file. Metadata starts as Unknown and can be updated when computed.
struct Repository {
    base: BaseRepository,
    file_metadata: HashMap<File, FileInfo>,
    /// Registered file by resolved path. A file reachable by several routes
    /// is registered under the first one found, while notify may report it
    /// under another, so events are matched through this map.
    routes: HashMap<PathBuf, File>,
    /// Resolved path recorded for each registered file (reverse of `routes`).
    resolved: HashMap<File, PathBuf>,
    /// Identity of each registered file when it was registered, to tell a
    /// replacement at the same path from the file that was indexed.
    identities: HashMap<File, FileIdentity>,
}

impl Repository {
    /// Create a new empty repository
    fn new() -> Self {
        Self {
            base: BaseRepository::default(),
            file_metadata: HashMap::default(),
            routes: HashMap::default(),
            resolved: HashMap::default(),
            identities: HashMap::default(),
        }
    }

    /// Insert a file to the repository
    fn insert(&mut self, file: File) -> Result<()> {
        let real = std::fs::canonicalize(file.as_path()).ok();
        self.insert_resolved(file, real)
    }

    /// Insert a file whose resolved path the caller already has.
    fn insert_resolved(&mut self, file: File, real: Option<PathBuf>) -> Result<()> {
        let file_info = FileInfo {
            file: file.clone(),
            time_range: TimeRange::Unknown,
        };

        self.base.insert(file.clone())?;
        // A registered route inserted again (retargeted or replaced) must not
        // leave its previous resolution pointing at it.
        if let Some(previous) = self.resolved.remove(&file) {
            if self.routes.get(&previous) == Some(&file) {
                self.routes.remove(&previous);
            }
        }
        if let Some(real) = real {
            self.routes.insert(real.clone(), file.clone());
            self.resolved.insert(file.clone(), real);
        }
        if let Some(identity) = FileIdentity::of(file.as_path()) {
            self.identities.insert(file.clone(), identity);
        }
        self.file_metadata.insert(file, file_info);

        Ok(())
    }

    /// Remove a file from the repository
    fn remove(&mut self, file: &File) -> Result<()> {
        self.base.remove(file)?;
        self.file_metadata.remove(file);
        if let Some(real) = self.resolved.remove(file) {
            if self.routes.get(&real) == Some(file) {
                self.routes.remove(&real);
            }
        }
        self.identities.remove(file);
        Ok(())
    }

    /// Whether the file now at a registered path is not the one registered
    /// there. Unknown identities count as unchanged.
    fn replaced(&self, file: &File) -> bool {
        self.identities.get(file).is_some_and(|registered| {
            FileIdentity::of(file.as_path()).is_some_and(|now| &now != registered)
        })
    }

    /// Re-registers routes through a symlink that now lead to another file,
    /// so a retargeted route does not keep the old file's indexed time range.
    /// A route whose new target another registration already reaches is
    /// dropped. Only routes that differ from their recorded resolution can
    /// have moved, so only those are resolved. Returns whether a route
    /// moved: the file it led to may now be reachable only by a route the
    /// registry suppressed, which a rescan registers.
    fn refresh_retargeted(&mut self) -> bool {
        self.refresh_retargeted_except(&std::collections::HashMap::new())
    }

    /// As `refresh_retargeted`, skipping routes a scan just resolved to their
    /// recorded path (`confirmed` maps resolved paths to the routes found).
    fn refresh_retargeted_except(
        &mut self,
        confirmed: &std::collections::HashMap<PathBuf, File>,
    ) -> bool {
        // Each route is resolved once: resolving it again after removing it
        // could hit a transient error and lose the registration.
        let moved: Vec<(File, Option<PathBuf>)> = self
            .routes
            .iter()
            .filter(|(recorded, file)| recorded.as_path() != file.as_path())
            .filter(|(recorded, file)| confirmed.get(*recorded) != Some(*file))
            // A route whose target no longer exists (a dangling symlink) moved
            // too: keeping it would keep the old target's identity and cached
            // index. Other errors (permissions, I/O, a stale network mount) may
            // be transient and keep the registration, as a rescan does.
            .filter_map(
                |(recorded, file)| match std::fs::canonicalize(file.as_path()) {
                    Ok(now) if now != *recorded => Some((file.clone(), Some(now))),
                    Ok(_) => None,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Some((file.clone(), None))
                    }
                    Err(_) => None,
                },
            )
            .collect();
        for (file, _) in &moved {
            info!("registered route now leads elsewhere: {:?}", file.path());
            if let Err(e) = self.remove(file) {
                error!("failed to remove retargeted file: {}", e);
            }
        }
        let any_moved = !moved.is_empty();
        for (file, now) in moved {
            let Some(now) = now else {
                info!("registered route no longer resolves: {:?}", file.path());
                continue;
            };
            // The registration recorded for the new target counts only while
            // it still leads there; a deleted route must not hide this one.
            let reached = self.routes.get(&now).is_some_and(|other| {
                std::fs::canonicalize(other.as_path()).is_ok_and(|there| there == now)
            });
            if reached {
                continue;
            }
            if let Err(e) = self.insert_resolved(file, Some(now)) {
                error!("failed to insert retargeted file: {}", e);
            }
        }
        any_moved
    }

    /// Whether `path` is another route to a registered journal file. The
    /// registered route is resolved again, because a symlink on it may have
    /// been retargeted since it was recorded; routes retargeted to `path` are
    /// re-recorded by `refresh_retargeted` on each scan and when a symlink is
    /// created in a watched tree, not per event, so this check stays O(1).
    fn is_alias(&self, path: &Path) -> bool {
        std::fs::canonicalize(path).is_ok_and(|real| self.is_alias_resolved(path, &real))
    }

    /// As `is_alias`, for a path whose resolved path the caller already has.
    fn is_alias_resolved(&self, path: &Path, real: &Path) -> bool {
        let alias = self.routes.get(real).is_some_and(|registered| {
            registered.as_path() != path
                && std::fs::canonicalize(registered.as_path()).is_ok_and(|now| now == real)
        });
        if alias {
            trace!("{:?} is already registered by another route", path);
        }
        alias
    }

    /// The resolved path recorded for a registered file.
    fn resolved_path(&self, file: &File) -> Option<PathBuf> {
        self.resolved.get(file).cloned()
    }

    /// The registered file a removal reported for `path` refers to: the file
    /// itself, or the route it was registered under. The file is gone, so its
    /// directory is resolved instead. If a file exists at the resolved path
    /// again, the registered file goes only when that is a different file (a
    /// replacement must be indexed on its own); the same file means the event
    /// is about another route, or the directory was retargeted since.
    fn registered_route(&self, path: &Path) -> Option<File> {
        let file = File::from_path(path)?;
        if self.file_metadata.contains_key(&file) {
            return Some(file);
        }
        let real = std::fs::canonicalize(path.parent()?)
            .ok()?
            .join(path.file_name()?);
        let registered = self.routes.get(&real)?;
        if std::fs::symlink_metadata(&real).is_ok() && !self.replaced(registered) {
            return None;
        }
        Some(registered.clone())
    }

    /// Keep only the files for which `keep` returns true
    fn retain_files(&mut self, mut keep: impl FnMut(&File) -> bool) {
        self.base.retain_files(&mut keep);
        self.file_metadata.retain(|file, _| keep(file));
        let registered = &self.file_metadata;
        self.routes.retain(|_, file| registered.contains_key(file));
        self.resolved
            .retain(|file, _| registered.contains_key(file));
        self.identities
            .retain(|file, _| registered.contains_key(file));
    }

    /// Find files in a time range
    ///
    /// Uses indexed metadata when available to filter out files that don't
    /// overlap with the requested time range. Falls back to base repository
    /// logic for files with unknown time ranges.
    fn find_files_in_range(&self, start: Seconds, end: Seconds) -> Vec<FileInfo> {
        let files: Vec<File> = self.base.find_files_in_range(start, end);

        files
            .into_iter()
            .filter_map(|file| {
                let file_info =
                    self.file_metadata
                        .get(&file)
                        .cloned()
                        .unwrap_or_else(|| FileInfo {
                            file: file.clone(),
                            time_range: TimeRange::Unknown,
                        });

                // Filter based on time range metadata if available
                let include = match file_info.time_range {
                    TimeRange::Unknown => {
                        // Don't know the time range yet, include it to be safe
                        true
                    }
                    TimeRange::Active { end: _file_end, .. } => {
                        // We could have the following check: file_end >= start
                        // However, imagine someone panning outside of the
                        // active's file time range and then going back to
                        // `now` with a small histogram time-range...
                        true
                    }
                    TimeRange::Bounded {
                        start: file_start,
                        end: file_end,
                        ..
                    } => {
                        // Archived file: check for exact overlap
                        // File range [file_start, file_end) overlaps with [start, end) if:
                        // file_start < end && file_end > start
                        file_start.0 < end.0 && file_end.0 > start.0
                    }
                };

                if include { Some(file_info) } else { None }
            })
            .collect()
    }

    /// Update time range metadata for a registered file. An update for a file
    /// that is no longer registered (an index job finishing after an unwatch)
    /// is dropped, so it cannot make a later rescan treat the file as known.
    fn update_file_info(&mut self, file_info: FileInfo) {
        if let Some(entry) = self.file_metadata.get_mut(&file_info.file) {
            *entry = file_info;
        }
    }
}

impl Default for Repository {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Registry
// ============================================================================

/// Journal file parsing needs absolute paths, and notify reports paths in the
/// form they were watched. Resolve once, lexically, and drop `.` components and
/// trailing and repeated separators, so each directory has a single key. Unlike
/// the log writer, which keeps absolute directories as given, the registry needs
/// one key per directory for overlapping watches.
fn absolute_directory(path: &str) -> Result<String> {
    std::path::absolute(path)?
        .components()
        .collect::<PathBuf>()
        .into_os_string()
        .into_string()
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "directory path is not valid UTF-8 once made absolute",
            )
            .into()
        })
}

/// Whether the recursive scan and notify watch of `outer` reach `inner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coverage {
    Covered,
    /// Proven unreachable: outside `outer`, through `..`, deeper than the
    /// scan goes, or behind a non-directory.
    NotCovered,
    /// A component no longer exists. A vanished directory needs no notify
    /// watch of its own, and its files are no longer reached.
    Missing,
    /// A component exists but could not be inspected (for example EACCES).
    /// Treated as covered: once `..` is rejected, only a plain name below
    /// `outer` gets here, which neither the scan nor a watch of its own can
    /// reach, so its files are kept (a rescan of `outer` does not drop them)
    /// and no watch is armed for it.
    Uninspectable,
}

/// Both the scan and the notify watch follow symlinks, as the Netdata plugin
/// does, but a `..` component leaves the tree and the scan stops
/// [`MAX_SCAN_DEPTH`] levels down, so a lexical prefix alone is not enough:
/// every component below `outer` must be a plain name naming a directory.
fn covers(outer: &str, inner: &Path) -> Coverage {
    let Ok(rest) = inner.strip_prefix(outer) else {
        return Coverage::NotCovered;
    };
    // Reject `..` before touching the disk, so an unreadable component in
    // front of it cannot hide it.
    if rest
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
        || rest.components().count() > MAX_SCAN_DEPTH
    {
        return Coverage::NotCovered;
    }
    let mut current = PathBuf::from(outer);
    for component in rest.components() {
        current.push(component);
        match std::fs::metadata(&current) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Coverage::NotCovered,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Coverage::Missing,
            Err(_) => return Coverage::Uninspectable,
        }
    }
    Coverage::Covered
}

/// Whether a watched directory reaches the journal file at `path`. A file
/// whose directory vanished is not reached; one whose directory cannot be
/// inspected is kept.
fn reached<'a>(mut watched: impl Iterator<Item = &'a String>, path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    watched.any(|dir| {
        matches!(
            covers(dir, parent),
            Coverage::Covered | Coverage::Uninspectable
        )
    })
}

/// Drops watched directories that no longer exist, as systemd frees a
/// journal directory once it is deleted, and returns them. A path with `..`
/// fails to resolve while any directory it passes through is missing, even
/// though its target and its notify watch are intact, so it is dropped only
/// when its own removal is reported.
fn drop_vanished(watched: &mut HashSet<String>) -> Vec<String> {
    let vanished: Vec<String> = watched
        .iter()
        .filter(|dir| {
            Path::new(dir.as_str())
                .components()
                .all(|c| !matches!(c, Component::ParentDir))
                && matches!(std::fs::metadata(dir.as_str()), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        })
        .cloned()
        .collect();
    for dir in &vanished {
        info!("watched directory {} no longer exists; dropping it", dir);
        watched.remove(dir);
    }
    vanished
}

/// Watched directories that need a notify watch: those not covered by
/// another watched directory's recursive watch. A directory reached through
/// a symlink below the other keeps its own watch: notify follows symlinks
/// only when it arms a watch, not for symlinks created later (it adds
/// watches on events flagged as directories, which a symlink is not).
fn outermost(watched: &HashSet<String>) -> HashSet<String> {
    watched
        .iter()
        .filter(|dir| {
            let dir = Path::new(dir.as_str());
            !watched.iter().any(|other| {
                Path::new(other.as_str()) != dir
                    && covers(other, dir) != Coverage::NotCovered
                    && !through_symlink(other, dir)
            })
        })
        .cloned()
        .collect()
}

/// Whether a component of `inner` below `outer` is a symlink.
fn through_symlink(outer: &str, inner: &Path) -> bool {
    let Ok(rest) = inner.strip_prefix(outer) else {
        return false;
    };
    let mut current = PathBuf::from(outer);
    rest.components().any(|component| {
        current.push(component);
        std::fs::symlink_metadata(&current).is_ok_and(|m| m.file_type().is_symlink())
    })
}

/// Internal state for Registry
struct RegistryInner {
    repository: Repository,
    /// Directories callers asked to watch, as normalized absolute paths
    watched_directories: HashSet<String>,
    /// The watched directories that hold a notify watch. notify keys watches
    /// by path and drops every watch below a removed one, so overlapping
    /// watches are never handed to it.
    armed_directories: HashSet<String>,
    monitor: Monitor,
}

impl RegistryInner {
    /// Move notify watches to `target`, returning the directories newly armed.
    ///
    /// Removes before adding, so a nested watch is gone before its parent's
    /// recursive watch is added. A failed removal means notify's state is
    /// unreliable, so the watcher is rebuilt. On failure the previous watches
    /// are restored.
    fn rearm(&mut self, target: HashSet<String>) -> Result<Vec<String>> {
        let to_remove: Vec<String> = self
            .armed_directories
            .difference(&target)
            .cloned()
            .collect();
        let to_add: Vec<String> = target
            .difference(&self.armed_directories)
            .cloned()
            .collect();

        let previous = self.armed_directories.clone();

        // notify drops every watch whose path starts with a removed one (a
        // `..` path), and inotify shares one watch per inode across symlinked
        // paths, so a removal can silently disarm a directory that stays in
        // the target. Re-arm everything from scratch instead.
        if !to_remove.is_empty() {
            for dir in &to_remove {
                if let Err(e) = self.disarm(dir) {
                    warn!("removing notify watch for {} failed ({})", dir, e);
                }
            }
            return match self.rebuild(&target) {
                Ok(()) => Ok(target.into_iter().collect()),
                Err(e) => {
                    self.restore(&previous);
                    Err(e)
                }
            };
        }
        for dir in &to_add {
            if let Err(e) = self.monitor.watch_directory(dir) {
                self.restore(&previous);
                return Err(e);
            }
        }

        self.armed_directories = target;
        Ok(to_add)
    }

    /// Replace all notify watches with a fresh watcher armed for `target`.
    /// Every directory in it must then be reconciled.
    ///
    /// One failing directory does not cost the others their watch: all are
    /// attempted, `armed_directories` records exactly those that succeeded,
    /// and the first error is returned.
    fn rebuild(&mut self, target: &HashSet<String>) -> Result<()> {
        self.armed_directories.clear();
        self.monitor.reset()?;
        let mut first_error = None;
        for dir in target {
            match self.monitor.watch_directory(dir) {
                Ok(()) => {
                    self.armed_directories.insert(dir.clone());
                }
                Err(e) => {
                    warn!("failed to arm notify watch for {}: {}", dir, e);
                    first_error.get_or_insert(e);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Return to the `previous` notify watches after a failed `rearm`, and
    /// rescan them for events lost meanwhile. Best effort, because the
    /// original error is the one returned; a directory that cannot be re-armed
    /// is logged and stays out of `armed_directories`.
    fn restore(&mut self, previous: &HashSet<String>) {
        if let Err(e) = self.rebuild(previous) {
            error!("failed to restore notify watches: {}", e);
        }
        for dir in self.armed_directories.clone() {
            self.reconcile_logged(&dir);
        }
    }

    /// Remove a notify watch; one notify already dropped counts as removed.
    fn disarm(&mut self, dir: &str) -> Result<()> {
        match self.monitor.unwatch_directory(dir) {
            Err(RegistryError::Notify(e)) if matches!(e.kind, notify::ErrorKind::WatchNotFound) => {
                warn!("notify watch for {} was already gone", dir);
                Ok(())
            }
            result => result,
        }
    }

    /// Make the registered files under `dir` match the disk. Needed wherever a
    /// notify watch changed hands, because events in between are lost.
    fn reconcile(&mut self, dir: &str) -> Result<()> {
        if self.reconcile_pass(dir)? {
            // A retargeted route left its old target, which another watched
            // directory may still reach by a route this registry suppressed.
            for other in self.watched_directories.clone() {
                if other != dir {
                    if let Err(e) = self.reconcile_pass(&other) {
                        error!("failed to rescan {}: {}", other, e);
                    }
                }
            }
        }
        Ok(())
    }

    /// One scan of `dir`; returns whether a registered route was found
    /// retargeted.
    fn reconcile_pass(&mut self, dir: &str) -> Result<bool> {
        let scan = scan_journal_tree(dir)?;
        let files = scan.files;
        info!("found {} journal files in {}", files.len(), dir);

        let moved = self.repository.refresh_retargeted_except(&scan.resolved);
        let found: HashSet<&str> = files.iter().map(File::path).collect();
        // Files under a watched directory this scan cannot reach (behind a
        // symlink, `..` or an unreadable component) belong to that directory's
        // own scan, and files under an unreadable entry are not proven gone.
        let unreached: Vec<&Path> = self
            .watched_directories
            .iter()
            .filter(|other| {
                other.as_str() != dir
                    && Path::new(other.as_str()).starts_with(dir)
                    && matches!(
                        covers(dir, Path::new(other.as_str())),
                        Coverage::NotCovered | Coverage::Uninspectable
                    )
            })
            .map(|other| Path::new(other.as_str()))
            .chain(scan.unreadable.iter().map(PathBuf::as_path))
            .collect();
        // A file the scan reached by another route keeps its registration
        // and indexed time range.
        let rerouted: HashSet<File> = self
            .repository
            .routes
            .iter()
            .filter(|(real, file)| {
                !found.contains(file.path())
                    && scan.resolved.contains_key(*real)
                    && std::fs::canonicalize(file.as_path()).is_ok_and(|now| &now == *real)
            })
            .map(|(_, file)| file.clone())
            .collect();
        // A file replaced at its registered path is registered again below,
        // so the replacement does not keep the old file's time range. That
        // covers every registered file this scan reaches, including ones
        // registered under another watched directory's route.
        let replaced: HashSet<File> = self
            .repository
            .file_metadata
            .keys()
            .filter(|file| {
                (file.as_path().starts_with(dir)
                    || self
                        .repository
                        .resolved
                        .get(*file)
                        .is_some_and(|real| scan.resolved.contains_key(real)))
                    && self.repository.replaced(file)
            })
            .cloned()
            .collect();
        self.repository.retain_files(|file| {
            let path = file.as_path();
            !replaced.contains(file)
                && (!path.starts_with(dir)
                    || found.contains(file.path())
                    || rerouted.contains(file)
                    || unreached.iter().any(|other| path.starts_with(other)))
        });
        drop(found);
        drop(files);

        // The scan resolved every file already; reuse that instead of
        // resolving each one again.
        for (real, file) in scan.resolved {
            // Inserting resets the time range, and indexing will not revisit
            // a file it has already covered.
            if self.repository.file_metadata.contains_key(&file)
                || self.repository.is_alias_resolved(file.as_path(), &real)
            {
                continue;
            }
            trace!("adding file to repository: {:?}", file.path());
            if let Err(e) = self.repository.insert_resolved(file, Some(real)) {
                error!("failed to insert file into repository: {}", e);
            }
        }
        Ok(moved)
    }

    /// Drops watched directories that no longer exist, with their notify
    /// watches, and forgets their files that no remaining watched directory
    /// reaches.
    fn forget_vanished(&mut self) {
        let vanished = drop_vanished(&mut self.watched_directories);
        self.forget_dropped(vanished);
    }

    /// A watched directory whose removal notify reported is dropped even if
    /// its path is not checkable (a `..` path), unless it exists again.
    ///
    /// A directory recreated before its removal is handled is a new inode:
    /// a watch of its own died with the old one, so the watcher is rebuilt;
    /// one covered by an ancestor is re-watched by notify on its creation, but
    /// files created before that are found only by a rescan.
    fn forget_removed(&mut self, dir: String) {
        if std::fs::metadata(&dir).is_ok() {
            if self.armed_directories.contains(&dir) {
                let armed = self.armed_directories.clone();
                if let Err(e) = self.rebuild(&armed) {
                    error!(
                        "failed to re-arm notify watches after {} was recreated: {}",
                        dir, e
                    );
                }
                for other in self.armed_directories.clone() {
                    self.reconcile_logged(&other);
                }
            } else {
                self.reconcile_logged(&dir);
            }
            return;
        }
        info!("watched directory {} was removed; dropping it", dir);
        self.watched_directories.remove(&dir);
        self.forget_dropped(vec![dir]);
        self.forget_vanished();
    }

    fn forget_dropped(&mut self, vanished: Vec<String>) {
        if vanished.is_empty() {
            return;
        }
        let watched = &self.watched_directories;
        self.repository.retain_files(|file| {
            let path = file.as_path();
            !vanished.iter().any(|dir| path.starts_with(dir)) || reached(watched.iter(), path)
        });
        // The kernel dropped the watch with the directory, but notify keeps its
        // entry, and removing it can disarm other watches (path prefix,
        // shared inode), so the watcher is rebuilt like any other removal.
        if vanished
            .iter()
            .any(|dir| self.armed_directories.contains(dir))
        {
            match self.rearm(outermost(&self.watched_directories)) {
                Ok(rearmed) => {
                    for dir in rearmed {
                        self.reconcile_logged(&dir);
                    }
                }
                Err(e) => error!("failed to re-arm notify watches: {}", e),
            }
        }
    }

    fn reconcile_logged(&mut self, dir: &str) {
        if let Err(e) = self.reconcile(dir) {
            error!("failed to rescan {}: {}", dir, e);
        }
    }
}

/// Coordinates file monitoring and repository management (thread-safe)
#[derive(Clone)]
pub struct Registry {
    inner: Arc<RwLock<RegistryInner>>,
}

impl Registry {
    /// Create a new registry with the given monitor
    pub fn new(monitor: Monitor) -> Self {
        let inner = RegistryInner {
            repository: Repository::new(),
            watched_directories: HashSet::default(),
            armed_directories: HashSet::default(),
            monitor,
        };

        Self {
            inner: Arc::new(RwLock::new(inner)),
        }
    }

    /// Watch a directory for journal files
    ///
    /// Starts monitoring, then scans the directory to discover existing files.
    /// A relative directory is resolved against the working directory at call
    /// time, lexically (symlinks and `..` are kept); an empty one is refused.
    /// Trailing separators are ignored. Directories may overlap: a directory
    /// inside or around one already watched is supported. Symlinked
    /// directories and journal files are followed, as the Netdata plugin does:
    /// each directory is scanned once by its resolved path, and the scan stops
    /// ten levels down. A directory reached only through `..` or below that
    /// depth keeps its own watch. A watched directory that no longer exists
    /// is dropped, with its files, at the next watch or unwatch call or when
    /// its removal is reported. On error the
    /// registry is left unchanged, except that a watch which could not be
    /// restored is logged and stays disarmed. After success, a failed rescan of
    /// a directory whose watch changed hands is logged, not returned, because
    /// the requested watch is in place.
    pub fn watch_directory(&self, path: &str) -> Result<()> {
        let dir = absolute_directory(path)?;
        let mut inner = self.inner.write();
        inner.forget_vanished();

        if inner.watched_directories.contains(&dir) {
            warn!("Directory {} is already being watched", dir);
            return Ok(());
        }

        let mut watched = inner.watched_directories.clone();
        watched.insert(dir.clone());
        let previous = inner.armed_directories.clone();
        let armed = inner.rearm(outermost(&watched))?;

        info!("scanning directory: {}", dir);
        if let Err(e) = inner.reconcile(&dir) {
            if inner.armed_directories != previous {
                inner.restore(&previous);
            }
            return Err(e);
        }
        inner.watched_directories = watched;
        // A rebuilt watcher re-armed other directories as well.
        for other in armed.iter().filter(|other| **other != dir) {
            inner.reconcile_logged(other);
        }

        info!(
            "now watching directory: {} (total directories: {})",
            dir,
            inner.watched_directories.len()
        );
        Ok(())
    }

    /// Stop watching a directory and forget its files
    ///
    /// The directory is resolved as in [`Registry::watch_directory`]. Every
    /// registered file under it is forgotten unless another watched directory
    /// still covers it; files on disk are never touched. On error the registry
    /// is left unchanged, except that a watch which could not be restored is
    /// logged and stays disarmed. After success, a failed rescan of a directory
    /// whose watch changed hands is logged, not returned, because the requested
    /// unwatch is done.
    pub fn unwatch_directory(&self, path: &str) -> Result<()> {
        let dir = absolute_directory(path)?;
        let mut inner = self.inner.write();
        inner.forget_vanished();

        if !inner.watched_directories.contains(&dir) {
            warn!("directory {} is not being watched", dir);
            return Ok(());
        }

        let mut watched = inner.watched_directories.clone();
        watched.remove(&dir);
        let rearmed = inner.rearm(outermost(&watched))?;

        inner.repository.retain_files(|file| {
            let path = file.as_path();
            !path.starts_with(&dir) || reached(watched.iter(), path)
        });
        inner.watched_directories = watched;
        for nested in &rearmed {
            inner.reconcile_logged(nested);
        }

        info!("stopped watching directory: {}", dir);
        Ok(())
    }

    /// Process a filesystem event from the monitor
    ///
    /// Handles creates, deletes, and renames. Call this for each event from the receiver.
    pub fn process_event(&self, event: Event) -> Result<()> {
        let mut inner = self.inner.write();

        match event.kind {
            EventKind::Create(_) => {
                for path in &event.paths {
                    Self::insert_event_path(&mut inner, path);
                }
            }
            EventKind::Remove(_) => {
                for path in &event.paths {
                    if let Some(dir) = path
                        .to_str()
                        .filter(|dir| inner.watched_directories.contains(*dir))
                    {
                        inner.forget_removed(dir.to_string());
                        continue;
                    }
                    Self::remove_event_path(&mut inner, path);
                }
            }
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
                Self::process_rename_event(&mut inner, &event.paths);
            }
            EventKind::Modify(ModifyKind::Name(rename_mode)) => {
                info!(
                    "unhandled modify event: '{:?}', expecting rename event for newly archived file",
                    rename_mode
                );
            }

            // Ignore other events (content modifications, access, etc.)
            _ => {}
        }
        Ok(())
    }

    /// Events queued before an unwatch must not bring its files back.
    fn is_watched(inner: &RegistryInner, path: &Path) -> bool {
        let watched = reached(inner.watched_directories.iter(), path);
        if !watched {
            trace!("ignoring event outside watched directories: {:?}", path);
        }
        watched
    }

    fn insert_event_path(inner: &mut RegistryInner, path: &Path) {
        if !Self::is_watched(inner, path) {
            return;
        }
        trace!("adding file to repository: {:?}", path);
        Self::refresh_if_symlink(inner, path);
        let Some(file) = File::from_path(path) else {
            warn!("path is not a valid journal file: {:?}", path);
            return;
        };
        Self::insert_event_file(inner, path, file);
    }

    /// Registers a journal file an event reported, unless another route
    /// already registers it or it is registered and unchanged (inserting
    /// would drop its indexed time range).
    fn insert_event_file(inner: &mut RegistryInner, path: &Path, file: File) {
        // A path that leads to no file (a dangling symlink, or a file already
        // gone) is skipped, as the scan skips it.
        if std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return;
        }
        if inner.repository.is_alias(path) {
            // The event may be the only sign that the file under another
            // registered route was replaced.
            Self::reinsert_if_replaced(inner, path);
            return;
        }
        if inner.repository.file_metadata.contains_key(&file) && !inner.repository.replaced(&file) {
            return;
        }
        info!("inserting file: {:?}", file.path());
        if let Err(e) = inner.repository.insert(file) {
            error!("failed to insert file: {}", e);
        }
    }

    fn remove_event_path(inner: &mut RegistryInner, path: &Path) {
        trace!("removing file from repository: {:?}", path);
        if File::from_path(path).is_none() {
            warn!("path is not a valid journal file: {:?}", path);
            return;
        }
        let Some(file) = inner.repository.registered_route(path) else {
            return;
        };
        let resolved = inner.repository.resolved_path(&file);
        if let Err(e) = inner.repository.remove(&file) {
            error!("failed to remove file: {}", e);
        }
        // Only the registered route went away (a symlink to the file): another
        // watched route the registry suppressed may still reach the file.
        if resolved.is_some_and(|real| std::fs::metadata(real).is_ok()) {
            for dir in inner.watched_directories.clone() {
                inner.reconcile_logged(&dir);
            }
        }
    }

    /// A symlink created inside a watched tree, to a directory or to a
    /// journal file, may retarget a registered route (`ln -sfn` replaces it
    /// by a rename). A route that moved may have left its old target
    /// reachable only by a suppressed route, so the watched directories are
    /// rescanned then.
    fn refresh_if_symlink(inner: &mut RegistryInner, path: &Path) {
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
            && inner.repository.refresh_retargeted()
        {
            for dir in inner.watched_directories.clone() {
                if let Err(e) = inner.reconcile_pass(&dir) {
                    error!("failed to rescan {}: {}", dir, e);
                }
            }
        }
    }

    fn process_rename_event(inner: &mut RegistryInner, paths: &[PathBuf]) {
        let Some((old_path, new_path)) = paths.first().zip(paths.get(1)) else {
            error!("rename event with unexpected path count: {:#?}", paths);
            return;
        };
        info!("rename event: {:?} -> {:?}", old_path, new_path);
        Self::remove_renamed_old_path(inner, old_path);
        Self::insert_renamed_new_path(inner, new_path);
    }

    fn remove_renamed_old_path(inner: &mut RegistryInner, old_path: &Path) {
        let Some(old_file) = inner.repository.registered_route(old_path) else {
            return;
        };
        info!("removing old file: {:?}", old_file.path());
        if let Err(e) = inner.repository.remove(&old_file) {
            error!("failed to remove old file: {}", e);
        }
    }

    fn reinsert_if_replaced(inner: &mut RegistryInner, path: &Path) {
        let Some(registered) = std::fs::canonicalize(path)
            .ok()
            .and_then(|real| inner.repository.routes.get(&real).cloned())
        else {
            return;
        };
        if !inner.repository.replaced(&registered) {
            return;
        }
        info!("registered file was replaced: {:?}", registered.path());
        if let Err(e) = inner.repository.remove(&registered) {
            error!("failed to remove replaced file: {}", e);
        }
        if let Err(e) = inner.repository.insert(registered) {
            error!("failed to insert replacement file: {}", e);
        }
    }
    fn insert_renamed_new_path(inner: &mut RegistryInner, new_path: &Path) {
        if !Self::is_watched(inner, new_path) {
            return;
        }
        Self::refresh_if_symlink(inner, new_path);
        let Some(new_file) = File::from_path(new_path) else {
            return;
        };
        Self::insert_event_file(inner, new_path, new_file);
    }

    /// Find files overlapping with a time range
    ///
    /// Uses indexed metadata to filter efficiently. Files with unknown or active time
    /// ranges are always included.
    pub fn find_files_in_range(&self, start: Seconds, end: Seconds) -> Result<Vec<FileInfo>> {
        let inner = self.inner.read();
        Ok(inner.repository.find_files_in_range(start, end))
    }

    /// The identity of the file registered under `file`, recorded when it was
    /// registered. An index built from a file with another identity describes
    /// a different file (the path was replaced or retargeted since).
    pub fn file_identity(&self, file: &File) -> Option<FileIdentity> {
        self.inner.read().repository.identities.get(file).cloned()
    }

    /// Update time range metadata after indexing a file. `source` is the
    /// identity of the file the index was built from (`FileIndex::source`);
    /// a result for a file that is no longer the one registered under this
    /// path is ignored, so a late index of a replaced file cannot overwrite
    /// the new file's time range. `None` skips the check.
    pub fn update_time_range(
        &self,
        file: &File,
        source: Option<&FileIdentity>,
        start_time: Seconds,
        end_time: Seconds,
        indexed_at: Seconds,
        online: bool,
    ) {
        let mut inner = self.inner.write();
        if FileIdentity::differs(source, inner.repository.identities.get(file)) {
            // The registry may have missed the replacement (an event it cannot
            // act on, such as a move into the tree); a result for the file now
            // at the path is current, and its identity becomes the recorded one.
            let current = FileIdentity::of(file.as_path());
            match source {
                Some(source) if current.as_ref() == Some(source) => {
                    inner
                        .repository
                        .identities
                        .insert(file.clone(), source.clone());
                }
                _ => {
                    trace!(
                        "ignoring time range indexed from a replaced file: {:?}",
                        file.path()
                    );
                    return;
                }
            }
        }

        let time_range = if online {
            TimeRange::Active {
                start: start_time,
                end: end_time,
                indexed_at,
            }
        } else {
            TimeRange::Bounded {
                start: start_time,
                end: end_time,
                indexed_at,
            }
        };

        let file_info = FileInfo {
            file: file.clone(),
            time_range,
        };
        inner.repository.update_file_info(file_info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuild_arms_every_directory_it_can_and_returns_the_failure() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut good = HashSet::default();
        for i in 0..8 {
            let path = dir.path().join(format!("watch-{i}"));
            std::fs::create_dir(&path).unwrap();
            good.insert(path.to_str().unwrap().to_string());
        }
        let missing = dir.path().join("missing").to_str().unwrap().to_string();
        let mut target = good.clone();
        target.insert(missing);

        let (monitor, _events) = Monitor::new().unwrap();
        let mut inner = RegistryInner {
            repository: Repository::new(),
            watched_directories: HashSet::default(),
            armed_directories: HashSet::default(),
            monitor,
        };
        assert!(inner.rebuild(&target).is_err());
        assert_eq!(inner.armed_directories, good);
    }

    /// A rescan that cannot read a subdirectory keeps the files registered
    /// under it, and those under a nested watched directory it cannot inspect:
    /// neither is proven gone.
    #[cfg(unix)]
    #[test]
    fn rescan_keeps_files_it_cannot_inspect() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("root");
        let p = root.join("p");
        let q = p.join("q");
        std::fs::create_dir_all(&q).unwrap();
        let in_p = p.join("system.journal");
        let in_q = q.join("user-1000.journal");
        std::fs::write(&in_p, b"").unwrap();
        std::fs::write(&in_q, b"").unwrap();
        let root_str = root.to_str().unwrap().to_string();

        let (monitor, _events) = Monitor::new().unwrap();
        let mut inner = RegistryInner {
            repository: Repository::new(),
            watched_directories: [root_str.clone(), q.to_str().unwrap().to_string()]
                .into_iter()
                .collect(),
            armed_directories: HashSet::default(),
            monitor,
        };
        inner.reconcile(&root_str).unwrap();
        let registered = |inner: &RegistryInner| -> Vec<PathBuf> {
            let mut paths: Vec<PathBuf> = inner
                .repository
                .file_metadata
                .keys()
                .map(|file| file.as_path().to_path_buf())
                .collect();
            paths.sort();
            paths
        };
        assert_eq!(registered(&inner), vec![in_q.clone(), in_p.clone()]);

        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&p).is_err();
        let rescanned = inner.reconcile(&root_str);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !unreadable {
            eprintln!("skipped: permissions do not restrict this user");
            return;
        }
        rescanned.unwrap();
        assert_eq!(registered(&inner), vec![in_q, in_p]);
    }

    /// Directories `a` and `b`, each holding `system.journal`, and `link`
    /// pointing to `a`.
    #[cfg(unix)]
    fn two_targets() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("system.journal"), b"").unwrap();
        std::fs::write(b.join("system.journal"), b"").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        (dir, a, b, link)
    }

    /// Point `link` at `target` instead.
    #[cfg(unix)]
    fn retarget(link: &Path, target: &Path) {
        std::fs::remove_file(link).unwrap();
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A registered route whose symlink was retargeted no longer suppresses
    /// the file it used to reach.
    #[cfg(unix)]
    #[test]
    fn retargeted_route_is_not_an_alias() {
        let (_dir, a, b, link) = two_targets();

        let mut repository = Repository::new();
        repository
            .insert(File::from_path(&link.join("system.journal")).unwrap())
            .unwrap();
        assert!(repository.is_alias(&a.join("system.journal")));
        retarget(&link, &b);
        assert!(!repository.is_alias(&a.join("system.journal")));
    }

    fn bounded(file: &File) -> FileInfo {
        FileInfo {
            file: file.clone(),
            time_range: TimeRange::Bounded {
                start: Seconds(1),
                end: Seconds(2),
                indexed_at: Seconds(3),
            },
        }
    }

    /// A retargeted route is registered again with a fresh time range, and
    /// then suppresses the new target's file (PR #31 review, decision 14).
    #[cfg(unix)]
    #[test]
    fn retargeted_route_is_registered_again() {
        let (_dir, a, b, link) = two_targets();
        let file = File::from_path(&link.join("system.journal")).unwrap();

        let mut repository = Repository::new();
        repository.insert(file.clone()).unwrap();
        repository.update_file_info(bounded(&file));
        retarget(&link, &b);
        repository.refresh_retargeted();

        assert!(matches!(
            repository.file_metadata[&file].time_range,
            TimeRange::Unknown
        ));
        assert!(repository.is_alias(&b.join("system.journal")));
        assert!(!repository.is_alias(&a.join("system.journal")));
    }

    /// A route retargeted to a file another registration already reaches is
    /// dropped instead of registering that file twice.
    #[cfg(unix)]
    #[test]
    fn route_retargeted_to_registered_file_is_dropped() {
        let (_dir, _a, b, link) = two_targets();
        let direct = File::from_path(&b.join("system.journal")).unwrap();

        let mut repository = Repository::new();
        repository
            .insert(File::from_path(&link.join("system.journal")).unwrap())
            .unwrap();
        repository.insert(direct.clone()).unwrap();
        retarget(&link, &b);
        repository.refresh_retargeted();

        assert_eq!(
            repository.file_metadata.keys().collect::<Vec<_>>(),
            vec![&direct]
        );
    }

    /// Inserting a registered route again after it was retargeted drops its
    /// previous resolution, so the old target is not reported as an alias of
    /// a route that no longer leads there (PR #31 review, decision 16).
    #[cfg(unix)]
    #[test]
    fn reinserted_route_drops_previous_resolution() {
        let (_dir, a, b, link) = two_targets();
        let file = File::from_path(&link.join("system.journal")).unwrap();
        let old = std::fs::canonicalize(a.join("system.journal")).unwrap();

        let mut repository = Repository::new();
        repository.insert(file.clone()).unwrap();
        assert!(repository.routes.contains_key(&old));
        retarget(&link, &b);
        repository.insert(file).unwrap();
        assert!(!repository.routes.contains_key(&old));
    }

    /// A retargeted route is not dropped as a duplicate because of a
    /// registration that no longer leads to its new target (a deleted
    /// route), so the new target stays registered (PR #31 review,
    /// decision 16).
    #[cfg(unix)]
    #[test]
    fn dead_registration_does_not_hide_retargeted_route() {
        let (dir, a, b, first) = two_targets();
        let second = dir.path().join("second");
        std::os::unix::fs::symlink(&b, &second).unwrap();
        let first_file = File::from_path(&first.join("system.journal")).unwrap();

        let mut repository = Repository::new();
        repository.insert(first_file.clone()).unwrap();
        repository
            .insert(File::from_path(&second.join("system.journal")).unwrap())
            .unwrap();
        std::fs::remove_file(&second).unwrap();
        retarget(&first, &b);
        assert!(repository.refresh_retargeted());

        assert!(repository.file_metadata.contains_key(&first_file));
        assert!(repository.is_alias(&b.join("system.journal")));
        assert!(!repository.is_alias(&a.join("system.journal")));
    }

    /// A file replaced at the resolved path of a registered route drops that
    /// registration when the removal arrives under another route, so the
    /// replacement is indexed on its own (PR #31 review, decision 15).
    #[cfg(unix)]
    #[test]
    fn replaced_file_drops_registration_under_other_route() {
        let (_dir, a, _b, link) = two_targets();
        let journal = a.join("system.journal");
        let file = File::from_path(&link.join("system.journal")).unwrap();

        let mut repository = Repository::new();
        repository.insert(file.clone()).unwrap();
        assert_eq!(repository.registered_route(&journal), None);
        let replacement = a.join("replacement.tmp");
        std::fs::write(&replacement, b"").unwrap();
        std::fs::rename(&replacement, &journal).unwrap();
        assert_eq!(repository.registered_route(&journal), Some(file));
    }

    /// A removal reported under an unregistered route does not drop the
    /// registered file while it still exists: the event is about another
    /// route, or the route's directory was retargeted.
    #[cfg(unix)]
    #[test]
    fn removal_under_other_route_keeps_existing_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let a = dir.path().join("a");
        std::fs::create_dir_all(&a).unwrap();
        let journal = a.join("system.journal");
        std::fs::write(&journal, b"").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&a, &link).unwrap();

        let mut repository = Repository::new();
        repository
            .insert(File::from_path(&journal).unwrap())
            .unwrap();
        assert_eq!(
            repository.registered_route(&link.join("system.journal")),
            None
        );
        std::fs::remove_file(&journal).unwrap();
        assert_eq!(
            repository.registered_route(&link.join("system.journal")),
            File::from_path(&journal)
        );
    }
}
