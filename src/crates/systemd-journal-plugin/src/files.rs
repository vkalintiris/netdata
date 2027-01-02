//! The journal files of the host: which there are, the times they cover and the source they have.
//!
//! One thread owns the file system work (see `watcher`), and queries read what it found.

use crate::host::{self, Names};
use journal::netdata::{
    NetdataFunctionState, NetdataJournalFileMetadata, file_boots_first_realtime,
    journal_file_source, journal_source_name,
};
use journal::{FileReader, ReaderOptions};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_DEPTH: usize = 10;

pub(crate) struct JournalFiles {
    host_prefix: Option<PathBuf>,
    state: RwLock<State>,
    /// Grows when a file appears or goes away.
    version: AtomicU64,
}

#[derive(Default)]
struct State {
    directories: Vec<PathBuf>,
    files: BTreeMap<PathBuf, JournalFile>,
    /// The first time seen of each boot. It stays after the file it came from is deleted.
    boots: HashMap<Vec<u8>, u64>,
    hostnames: HashMap<IpAddr, Option<String>>,
    user_names: Names,
    group_names: Names,
    is_scan_complete: bool,
}

#[derive(Debug, Clone, Default)]
struct JournalFile {
    metadata: NetdataJournalFileMetadata,
    /// The boots of the file whose first time is known.
    boots: HashSet<Vec<u8>>,
    /// Files that cannot be opened are queried too, so that users learn about them.
    is_readable: bool,
}

/// What a scan of the directories found.
#[derive(Debug, Default)]
struct Scan {
    directories: HashSet<PathBuf>,
    files: BTreeSet<PathBuf>,
    /// Symbolic links to journal files, and the files they lead to.
    file_links: Vec<(PathBuf, PathBuf)>,
    /// All symbolic links to directories and journal files.
    links: HashSet<PathBuf>,
}

impl JournalFiles {
    pub(crate) fn new(host_prefix: Option<PathBuf>) -> Self {
        let mut directories = vec![
            PathBuf::from("/run/log/journal"),
            PathBuf::from("/var/log/journal"),
        ];
        if let Some(prefix) = &host_prefix {
            directories.push(prefix.join("var/log/journal"));
            directories.push(prefix.join("run/log/journal"));
        }
        let session = realtime_usec(SystemTime::now()) / 1_000_000 * 1_000_000;
        Self {
            host_prefix,
            state: RwLock::new(State {
                directories,
                ..State::default()
            }),
            version: AtomicU64::new(session),
        }
    }

    pub(crate) fn directories(&self) -> Vec<PathBuf> {
        self.read().directories.clone()
    }

    pub(crate) fn set_directories(&self, directories: Vec<PathBuf>) {
        self.write().directories = directories;
    }

    /// The files to query.
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        self.read().files.keys().cloned().collect()
    }

    /// Finds the files of all directories again. `on_directory` is called for each directory before
    /// it is read, so that a watch set there misses nothing. Returns the symbolic links on the way.
    pub(crate) fn rescan(&self, on_directory: &mut dyn FnMut(&Path)) -> HashSet<PathBuf> {
        // The name service may answer now.
        self.write().hostnames.retain(|_, name| name.is_some());
        let mut scan = Scan::default();
        for directory in self.directories() {
            scan.directory(&directory, 0, on_directory);
        }
        let (paths, links) = scan.into_paths();
        let gone: Vec<PathBuf> = {
            let state = self.read();
            state
                .files
                .keys()
                .filter(|path| !paths.contains(*path))
                .cloned()
                .collect()
        };
        for path in gone {
            self.remove(&path);
        }
        for path in &paths {
            self.update(path);
        }

        let prefix = self.host_prefix.as_deref();
        let user_names = host::read_names(prefix, "etc/passwd");
        let group_names = host::read_names(prefix, "etc/group");
        let mut state = self.write();
        state.user_names = user_names;
        state.group_names = group_names;
        state.is_scan_complete = true;
        links
    }

    /// Reads the times of a file that is new or changed.
    pub(crate) fn update(&self, path: &Path) {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => {
                self.remove(path);
                return;
            }
        };
        let modified = metadata.modified().map(realtime_usec).unwrap_or_default();
        let known = self.read().files.get(path).cloned();
        if let Some(known) = &known
            && known.is_readable
            && known.metadata.file_last_modified_usec == Some(modified)
        {
            return;
        }

        let is_new = known.is_none();
        let mut file = known.unwrap_or_else(|| self.new_file(path));
        let was_readable = is_new || file.is_readable;
        file.metadata.file_last_modified_usec = Some(modified);
        let mut boots = Vec::new();
        match FileReader::open_with_options(path, ReaderOptions::snapshot()) {
            Ok(mut reader) => {
                let header = reader.header();
                let (first, last) = covered_times(
                    path,
                    header.head_entry_realtime,
                    header.tail_entry_realtime,
                    modified,
                );
                file.metadata.msg_first_realtime_usec = Some(first);
                file.metadata.msg_last_realtime_usec = Some(last);
                file.is_readable = true;
                boots = file_boots_first_realtime(&mut reader, |id| !file.boots.contains(id));
                file.boots.extend(boots.iter().map(|(id, _)| id.clone()));
            }
            Err(err) => {
                if was_readable {
                    tracing::warn!("cannot open journal file '{}': {err}", path.display());
                }
                file.metadata.msg_first_realtime_usec = Some(0);
                file.metadata.msg_last_realtime_usec = Some(modified);
                file.is_readable = false;
            }
        }

        let mut state = self.write();
        for (boot_id, first) in boots {
            let known = state.boots.entry(boot_id).or_insert(first);
            *known = first.min(*known);
        }
        // A query may have learned the delta of the file in the meantime.
        if let Some(current) = state.files.get(path) {
            file.metadata.journal_vs_realtime_delta_usec =
                current.metadata.journal_vs_realtime_delta_usec;
        }
        state.files.insert(path.to_path_buf(), file);
        drop(state);
        if is_new {
            self.version.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Forgets a file, or all files under a directory. Returns whether there were any.
    pub(crate) fn remove(&self, path: &Path) -> bool {
        let mut state = self.write();
        let before = state.files.len();
        state.files.retain(|file, _| !file.starts_with(path));
        let removed = before - state.files.len();
        drop(state);
        self.version.fetch_add(removed as u64, Ordering::Relaxed);
        removed != 0
    }

    fn new_file(&self, path: &Path) -> JournalFile {
        let (source_type, source_name) = journal_file_source(path);
        JournalFile {
            metadata: NetdataJournalFileMetadata {
                source_type: Some(source_type),
                source_name: source_name.map(|name| self.name_remote_address(name)),
                ..NetdataJournalFileMetadata::default()
            },
            ..JournalFile::default()
        }
    }

    /// Remote journals are named after the address that sent them, when it has no name there.
    fn name_remote_address(&self, source: String) -> String {
        let Some(address) = source
            .strip_prefix("remote-")
            .and_then(|address| address.parse::<IpAddr>().ok())
        else {
            return source;
        };
        let known = self.read().hostnames.get(&address).cloned();
        let hostname = known.unwrap_or_else(|| {
            let hostname = host::hostname_of(address);
            self.write().hostnames.insert(address, hostname.clone());
            hostname
        });
        match hostname {
            Some(hostname) => journal_source_name("remote-", &hostname),
            None => source,
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, State> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, State> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Lets queries read the registry, and store the time deltas they learn.
pub(crate) struct QueryState<'a>(pub(crate) &'a JournalFiles);

impl NetdataFunctionState for QueryState<'_> {
    fn file_metadata(&self, path: &Path) -> Option<NetdataJournalFileMetadata> {
        let state = self.0.read();
        state.files.get(path).map(|file| file.metadata.clone())
    }

    fn update_file_journal_vs_realtime_delta_usec(&mut self, path: &Path, delta_usec: u64) {
        if let Some(file) = self.0.write().files.get_mut(path) {
            let known = &mut file.metadata.journal_vs_realtime_delta_usec;
            *known = Some(known.unwrap_or_default().max(delta_usec));
        }
    }

    fn sources_version(&self) -> u64 {
        self.0.version.load(Ordering::Relaxed)
    }

    fn boot_first_realtime_usec(&self, boot_id: &[u8]) -> Option<u64> {
        self.0.read().boots.get(boot_id).copied()
    }

    fn user_names(&self) -> Names {
        Arc::clone(&self.0.read().user_names)
    }

    fn group_names(&self) -> Names {
        Arc::clone(&self.0.read().group_names)
    }

    fn is_scan_complete(&self) -> bool {
        self.0.read().is_scan_complete
    }
}

impl Scan {
    fn directory(&mut self, path: &Path, depth: usize, on_directory: &mut dyn FnMut(&Path)) {
        // Links may lead to a directory twice, or into a loop.
        let Ok(canonical) = std::fs::canonicalize(path) else {
            return;
        };
        if depth > MAX_DEPTH || !canonical.is_dir() || !self.directories.insert(canonical) {
            return;
        }
        on_directory(path);
        let entries = match std::fs::read_dir(path) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::warn!("cannot read directory '{}': {err}", path.display());
                return;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                self.directory(&path, depth + 1, on_directory);
            } else if file_type.is_symlink() {
                let Ok(target) = std::fs::canonicalize(&path) else {
                    continue;
                };
                if target.is_dir() {
                    self.links.insert(path);
                    self.directory(&target, depth + 1, on_directory);
                } else if is_journal_file(&path) && target.is_file() {
                    self.links.insert(path.clone());
                    self.file_links.push((path, target));
                }
            } else if file_type.is_file() && is_journal_file(&path) {
                self.files.insert(path);
            }
        }
    }

    /// The files, and the links on the way. Links to a file that was found itself are left out of the
    /// files: its entries would count twice.
    fn into_paths(self) -> (BTreeSet<PathBuf>, HashSet<PathBuf>) {
        let mut paths = self.files;
        let mut targets: HashSet<PathBuf> = paths
            .iter()
            .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
            .collect();
        for (link, target) in self.file_links {
            if targets.insert(target) {
                paths.insert(link);
            }
        }
        (paths, self.links)
    }
}

pub(crate) fn is_journal_file(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().as_encoded_bytes();
    [&b".journal"[..], b".journal~"]
        .iter()
        .any(|extension| name.len() > extension.len() && name.ends_with(extension))
}

/// The first and last time of a file, from its header, or else its name and its modification time.
fn covered_times(path: &Path, head: u64, tail: u64, modified: u64) -> (u64, u64) {
    let first = match head {
        0 => time_in_name(path).unwrap_or(0),
        head => head,
    };
    let last = match tail {
        0 => modified,
        tail => tail,
    };
    (first.min(last), first.max(last))
}

/// Archived files are named `system@<writer id>-<first sequence number>-<first time>.journal`.
fn time_in_name(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    let (_, archived) = name.strip_suffix(".journal")?.split_once('@')?;
    let mut parts = archived.split('-');
    let (writer, sequence, time) = (parts.next()?, parts.next()?, parts.next()?);
    let is_hex = |text: &str, len| text.len() == len && text.bytes().all(|b| b.is_ascii_hexdigit());
    if parts.next().is_some() || !is_hex(writer, 32) || !is_hex(sequence, 16) || !is_hex(time, 16) {
        return None;
    }
    u64::from_str_radix(time, 16).ok()
}

fn realtime_usec(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_micros() as u64)
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A journal with entries of one boot, at the given seconds.
    pub(crate) fn write_journal(path: &Path, boot: u8, seconds: &[u64]) {
        use journal_core::file::{JournalFile, JournalFileOptions, JournalWriter, MmapMut};
        let id = |seed: u8| uuid::Uuid::from_bytes([seed; 16]);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = journal_core::repository::File::from_path(path).unwrap();
        let options = JournalFileOptions::new(id(101), id(boot), id(102));
        let mut file = JournalFile::<MmapMut>::create(&file, options).unwrap();
        let mut writer = JournalWriter::new(&mut file, 1, id(boot)).unwrap();
        let boot_id = format!("_BOOT_ID={}", id(boot).simple());
        for second in seconds {
            let payloads: [&[u8]; 3] = [b"MESSAGE=text", b"PRIORITY=6", boot_id.as_bytes()];
            let usec = second * 1_000_000;
            writer.add_entry(&mut file, &payloads, usec, usec).unwrap();
        }
        file.sync().unwrap();
    }

    pub(crate) fn make_fifo(path: &Path) {
        nix::unistd::mkfifo(path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    }

    fn scanned(directory: &Path) -> JournalFiles {
        let files = JournalFiles::new(None);
        files.set_directories(vec![directory.to_path_buf()]);
        files.rescan(&mut |_| {});
        files
    }

    #[test]
    fn a_scan_finds_each_journal_once_and_knows_its_times() {
        let root = tempfile::tempdir().unwrap();
        let journals = root.path().join("journal");
        let system = journals.join("machine/system.journal");
        write_journal(&system, 1, &[100, 200]);
        write_journal(&journals.join("machine.web/system.journal"), 1, &[50]);
        write_journal(&root.path().join("other/user-1.journal"), 2, &[300]);
        std::fs::write(journals.join("machine/notes.txt"), "x").unwrap();
        make_fifo(&journals.join("machine/fifo.journal"));
        symlink(
            journals.join("machine/fifo.journal"),
            journals.join("machine/link.journal"),
        )
        .unwrap();
        symlink(root.path().join("other"), journals.join("linked")).unwrap();
        symlink(&journals, journals.join("machine/loop")).unwrap();
        symlink(&system, journals.join("again.journal")).unwrap();

        let files = scanned(&journals);
        assert_eq!(files.paths().len(), 3, "{:?}", files.paths());
        let state = QueryState(&files);
        assert!(state.is_scan_complete());
        let metadata = state.file_metadata(&system).unwrap();
        assert_eq!(metadata.msg_first_realtime_usec, Some(100_000_000));
        assert_eq!(metadata.msg_last_realtime_usec, Some(200_000_000));
        let web = state
            .file_metadata(&journals.join("machine.web/system.journal"))
            .unwrap();
        assert_eq!(web.source_name.as_deref(), Some("namespace-web"));
        let boot = "01".repeat(16);
        assert_eq!(
            state.boot_first_realtime_usec(boot.as_bytes()),
            Some(50_000_000)
        );

        let version = state.sources_version();
        files.rescan(&mut |_| {});
        assert_eq!(state.sources_version(), version);
        std::fs::remove_dir_all(journals.join("machine.web")).unwrap();
        files.rescan(&mut |_| {});
        assert_eq!(files.paths().len(), 2);
        assert_ne!(state.sources_version(), version);
    }

    #[test]
    fn a_file_that_could_not_be_read_is_tried_again() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("system.journal");
        std::fs::write(&path, "x").unwrap();
        let files = scanned(root.path());
        // The query reports it.
        assert_eq!(files.paths(), std::slice::from_ref(&path));
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let times = |files: &JournalFiles| {
            let metadata = QueryState(files).file_metadata(&path).unwrap();
            (
                metadata.msg_first_realtime_usec,
                metadata.msg_last_realtime_usec,
            )
        };
        assert_eq!(times(&files), (Some(0), Some(realtime_usec(modified))));

        std::fs::remove_file(&path).unwrap();
        write_journal(&path, 1, &[100]);
        // The same modification time as when it could not be read.
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(modified).unwrap();
        files.rescan(&mut |_| {});
        assert_eq!(times(&files), (Some(100_000_000), Some(100_000_000)));
    }

    #[test]
    fn learned_deltas_survive_updates_of_the_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("system.journal");
        write_journal(&path, 1, &[100]);
        let files = scanned(root.path());
        QueryState(&files).update_file_journal_vs_realtime_delta_usec(&path, 7);
        QueryState(&files).update_file_journal_vs_realtime_delta_usec(&path, 5);
        std::fs::remove_file(&path).unwrap();
        write_journal(&path, 1, &[100, 200]);
        files.update(&path);
        let metadata = QueryState(&files).file_metadata(&path).unwrap();
        assert_eq!(metadata.journal_vs_realtime_delta_usec, Some(7));
        assert_eq!(metadata.msg_last_realtime_usec, Some(200_000_000));
    }

    #[test]
    fn names_of_archived_files_have_their_first_time() {
        let name = |time: &str| {
            format!(
                "/j/system@{}-{}-{time}.journal",
                "a".repeat(32),
                "0".repeat(16)
            )
        };
        assert_eq!(time_in_name(Path::new(&name("000000000000000f"))), Some(15));
        assert_eq!(time_in_name(Path::new(&name("f"))), None);
        assert_eq!(time_in_name(Path::new("/j/system.journal")), None);
        assert_eq!(
            covered_times(Path::new("/j/system.journal"), 0, 0, 9),
            (0, 9)
        );
    }
}
