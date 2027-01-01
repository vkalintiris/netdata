// SPDX-License-Identifier: GPL-3.0-or-later
//! The way to the daemon on Unix: a socket in its run directory. The command ends where its sender closes his side.

use std::fs::{self, DirBuilder};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use nix::unistd::{AccessFlags, access};

/// The socket: `NETDATA_PIPENAME`, or a fixed name in the run directory.
pub fn channel(variable: Option<String>, run_dir: &Path) -> PathBuf {
    match variable.filter(|v| !v.is_empty()) {
        Some(path) => path.into(),
        None => run_dir.join("netdata.pipe"),
    }
}

/// Where the daemon would make its run directory.
pub(crate) fn usual_run_dir() -> PathBuf {
    let parent = nd_sys::unix::RUN_DIRECTORIES.first().unwrap_or(&"/run");
    Path::new(parent).join("netdata")
}

fn make(dir: &Path, mode: u32) -> io::Result<()> {
    DirBuilder::new().mode(mode).create(dir)
}

fn writable(dir: &Path) -> bool {
    dir.is_dir() && access(dir, AccessFlags::W_OK).is_ok()
}

/// The directory of the pid file and of the socket for commands. The daemon gives in `create` who it
/// will run as, and gets one that is made if need be; `netdatacli` only searches.
pub fn run_dir(environment: Option<&str>, create: Option<u32>) -> Option<PathBuf> {
    let user = create;
    let create = user.is_some();
    let good = |dir: &Path| {
        if create { writable(dir) } else { dir.is_dir() }
    };
    if let Some(dir) = environment.filter(|d| !d.is_empty()).map(PathBuf::from)
        && good(&dir)
    {
        return Some(dir);
    }
    for parent in nd_sys::unix::RUN_DIRECTORIES {
        let dir = Path::new(parent).join("netdata");
        if create && !dir.exists() && writable(Path::new(parent)) {
            let _ = make(&dir, 0o755);
        }
        if good(&dir) {
            return Some(dir);
        }
    }
    let dir = PathBuf::from("/tmp/netdata");
    if create && !dir.exists() {
        let _ = make(&dir, 0o755);
    }
    // anybody can make a directory in /tmp: one of somebody else would get our files
    let is_ours = |uid| uid == nix::unistd::geteuid().as_raw() || Some(uid) == user;
    let ours =
        fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && (!create || is_ours(m.uid())));
    (ours && good(&dir)).then_some(dir)
}

/// What to do about a connection that was refused.
pub(crate) fn advice(_: &io::Error) -> &'static str {
    "Make sure the netdata service is running."
}

pub(crate) struct Connection(UnixStream);

impl Connection {
    pub fn open(channel: &Path) -> io::Result<Self> {
        UnixStream::connect(channel).map(Self)
    }

    /// Sends a command, and gives the bytes of its answer.
    pub fn ask(&mut self, command: &str) -> io::Result<Vec<u8>> {
        self.0.write_all(command.as_bytes())?;
        self.0.shutdown(std::net::Shutdown::Write)?;
        let mut answer = Vec::new();
        self.0.read_to_end(&mut answer)?;
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_directory_of_the_environment_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(run_dir(Some(path), Some(0)).as_deref(), Some(dir.path()));
        assert_ne!(
            run_dir(Some("/nonexistent"), None).as_deref(),
            Some(Path::new("/nonexistent"))
        );
    }
}
