// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the files live, how the newest is found and how one is replaced.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::crash::CrashWriter;

pub const STATUS_FILENAME: &str = "status-netdata.json";
/// The shutdown progress records. They are not synced, so that a slow disk does not delay the shutdown, and they
/// have their own file, so that a power loss cannot empty the synced record.
pub const PROGRESS_FILENAME: &str = "status-netdata-progress.json";
/// The events already reported.
pub(crate) const REPORTED_FILENAME: &str = "reported-netdata.json";

/// The largest file that is read, the limit of the C daemon.
const READ_LIMIT: u64 = 65536;

/// The directory of the files and the ones to use when it cannot be written.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Locations {
    pub primary: PathBuf,
    /// In the order they are tried.
    pub fallbacks: Vec<PathBuf>,
    /// Who the daemon runs as. In a directory of others only files of this user and of root are ours.
    pub user: u32,
}

impl Locations {
    /// The directories where the C daemon keeps its files.
    pub fn new(varlib_dir: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>, user: u32) -> Self {
        Self {
            primary: varlib_dir.into(),
            fallbacks: vec![cache_dir.into(), "/tmp".into(), "/run".into()],
            user,
        }
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.primary).chain(&self.fallbacks)
    }

    /// Opens a copy, if it is one: a save makes regular files only. `/tmp` is for everybody, so the owner of a file
    /// there is asked.
    fn open(&self, dir: &Path, filename: &str) -> Option<(fs::File, SystemTime)> {
        let path = dir.join(filename);
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        // O_NONBLOCK keeps a FIFO that replaced the file from blocking the open
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW)
            .open(path)
            .ok()?;
        let found = file.metadata().ok()?;
        let ours = [0, self.user].contains(&found.uid())
            || fs::metadata(dir).is_ok_and(|dir| dir.uid() == found.uid());
        let modified = found.modified().ok()?;
        (found.is_file() && found.len() > 0 && ours).then_some((file, modified))
    }

    /// The content of the newest non-empty copy; the primary directory wins a tie.
    pub(crate) fn read_newest(&self, filename: &str) -> Option<Vec<u8>> {
        let mut newest: Option<(fs::File, SystemTime)> = None;
        for dir in self.all() {
            if let Some(found) = self.open(dir, filename)
                && newest.as_ref().is_none_or(|(_, time)| found.1 > *time)
            {
                newest = Some(found);
            }
        }
        let mut data = Vec::new();
        newest?.0.take(READ_LIMIT + 1).read_to_end(&mut data).ok()?;
        (data.len() as u64 <= READ_LIMIT).then_some(data)
    }

    /// Replaces the file in the primary directory, or in the first fallback that works. Returns the directory used.
    /// With `crash`, nothing is replaced once it has recorded a crash.
    pub(crate) fn save(
        &self,
        filename: &str,
        data: &[u8],
        sync: bool,
        crash: Option<&CrashWriter>,
    ) -> Option<&Path> {
        self.all()
            .find(|dir| replace(dir, filename, data, sync, crash).is_ok())
            .map(PathBuf::as_path)
    }

    pub(crate) fn remove_fallbacks(&self, filename: &str) {
        for dir in self.fallbacks.iter().filter(|d| **d != self.primary) {
            // most of them do not exist
            let _ = fs::remove_file(dir.join(filename));
        }
    }

    pub(crate) fn remove(&self, filename: &str) {
        let _ = fs::remove_file(self.primary.join(filename));
        self.remove_fallbacks(filename);
    }
}

/// Writes a temporary file and renames it over the target.
fn replace(
    dir: &Path,
    filename: &str,
    data: &[u8],
    sync: bool,
    crash: Option<&CrashWriter>,
) -> io::Result<()> {
    let target = dir.join(filename);
    let temp = dir.join(format!("{filename}-{}", std::process::id()));
    // whatever is there, a link included, is not written through
    let _ = fs::remove_file(&temp);
    let written = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(data)?;
        // readable by the group whatever the umask is
        file.set_permissions(fs::Permissions::from_mode(0o664))?;
        if sync {
            file.sync_all()?;
        }
        let rename = || fs::rename(&temp, &target);
        match crash {
            Some(crash) => crash
                .unless_crashed(rename)
                .unwrap_or_else(|| Err(io::Error::other("a crash was recorded"))),
            None => rename(),
        }
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}
