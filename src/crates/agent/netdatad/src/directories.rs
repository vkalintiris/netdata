// SPDX-License-Identifier: GPL-3.0-or-later
//! The directories the daemon needs, and the lock that keeps a second daemon out of them.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nd_config::sections::directories::Directories;
use nix::fcntl::{Flock, FlockArg};
use nix::unistd::{AccessFlags, access};

/// Its place, next to the machine GUID that must not be shared by two daemons.
const LOCK_FILE: &str = "netdata.lock";

fn make(dir: &Path, mode: u32) -> io::Result<()> {
    DirBuilder::new().mode(mode).create(dir)
}

fn usable(dir: &Path) -> bool {
    dir.is_dir() && access(dir, AccessFlags::R_OK | AccessFlags::X_OK).is_ok()
}

/// Checks a directory, or makes it when `create` gives its mode. The error names what is wrong with which part of the
/// path.
pub fn require(name: &str, dir: &Path, create: Option<u32>) -> Result<(), String> {
    let shown = dir.display();
    if !dir.is_absolute() {
        return Err(format!(
            "Invalid directory path (must be an absolute path): '{shown}' ({name})"
        ));
    }
    if usable(dir) || create.is_some_and(|mode| make(dir, mode).is_ok()) {
        return Ok(());
    }
    let problem = |text: String| Err(format!("Required directory: '{shown}' ({name}) - {text}"));
    let parents: Vec<&Path> = dir.ancestors().skip(1).collect();
    for parent in parents.into_iter().rev() {
        match fs::metadata(parent) {
            Err(e) => {
                return problem(format!(
                    "Missing or inaccessible component: '{}' ({e})",
                    parent.display()
                ));
            }
            Ok(m) if !m.is_dir() => {
                return problem(format!(
                    "Component '{}' exists but is not a directory.",
                    parent.display()
                ));
            }
            Ok(_) => {}
        }
    }
    match fs::metadata(dir) {
        Err(e) => problem(format!("Missing or inaccessible: '{shown}' ({e})")),
        Ok(m) if !m.is_dir() => problem(format!("'{shown}' exists but is not a directory.")),
        Ok(_) => problem(format!("Insufficient permissions for: '{shown}'")),
    }
}

/// Everything C calls a required directory, in its order.
pub fn require_all(dirs: &Directories) -> Result<(), String> {
    require("NETDATA_CONFIG_DIR", &dirs.config, None)?;
    require("NETDATA_STOCK_CONFIG_DIR", &dirs.stock_config, None)?;
    require("NETDATA_STOCK_DATA_DIR", &dirs.stock_data, None)?;
    let plugins = dirs.plugins.first().map_or(Path::new(""), PathBuf::as_path);
    require("NETDATA_PLUGINS_DIR", plugins, None)?;
    require("NETDATA_WEB_DIR", &dirs.web, None)?;
    require("NETDATA_CACHE_DIR", &dirs.cache, Some(0o775))?;
    require("NETDATA_LIB_DIR", &dirs.lib, Some(0o775))?;
    require("NETDATA_LOG_DIR", &dirs.log, Some(0o775))?;
    require("CLAIMING_DIR", &dirs.cloud, Some(0o770))
}

/// The logs open before the directories are checked, so the first start makes their directory early. What fails here is
/// reported by [`require_all`].
pub fn make_log_dir(dirs: &Directories) {
    let _ = make(&dirs.log, 0o775);
}

fn writable(dir: &Path) -> bool {
    dir.is_dir() && access(dir, AccessFlags::W_OK).is_ok()
}

/// The directory of the pid file and of the socket for commands. `create` for the daemon; `netdatacli` only searches.
pub fn run_dir(environment: Option<&str>, create: bool) -> Option<PathBuf> {
    let good = |dir: &Path| {
        if create { writable(dir) } else { dir.is_dir() }
    };
    if let Some(dir) = environment.filter(|d| !d.is_empty()).map(PathBuf::from)
        && good(&dir)
    {
        return Some(dir);
    }
    for parent in ["/run", "/var/run"] {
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
    let ours = fs::symlink_metadata(&dir)
        .is_ok_and(|m| m.is_dir() && (!create || m.uid() == nix::unistd::geteuid().as_raw()));
    (ours && good(&dir)).then_some(dir)
}

/// What came of [`lock`].
pub enum Lock {
    /// Ours until the process ends.
    Taken(Flock<File>),
    /// Another daemon runs with these directories.
    Busy,
    /// There is no such directory yet, or it takes no file.
    Unavailable,
}

/// Locks the directory `lib`. A file there would be damaged by two daemons, however different their ports are.
pub fn lock(lib: &Path) -> Lock {
    let opened = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lib.join(LOCK_FILE));
    let Ok(file) = opened else {
        return Lock::Unavailable;
    };
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(lock) => Lock::Taken(lock),
        Err((_, nix::Error::EWOULDBLOCK)) => Lock::Busy,
        // a file system without locks
        Err(_) => Lock::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_part_of_the_path_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let error = require("X", &dir.path().join("a/b"), Some(0o775)).unwrap_err();
        assert!(
            error.contains("Missing or inaccessible component"),
            "{error}"
        );
        assert!(error.contains(&dir.path().join("a").display().to_string()));

        fs::write(dir.path().join("a"), "").unwrap();
        let error = require("X", &dir.path().join("a/b"), Some(0o775)).unwrap_err();
        assert!(error.contains("is not a directory"), "{error}");
        let error = require("X", &dir.path().join("a"), None).unwrap_err();
        assert!(error.contains("is not a directory"), "{error}");
        assert!(
            require("X", Path::new("a"), None)
                .unwrap_err()
                .contains("absolute")
        );
        require("X", &dir.path().join("new"), Some(0o775)).unwrap();
        assert!(dir.path().join("new").is_dir());
    }

    #[test]
    fn the_lock_keeps_a_second_one_out() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock(dir.path());
        assert!(matches!(first, Lock::Taken(_)));
        assert!(matches!(lock(dir.path()), Lock::Busy));
        drop(first);
        assert!(matches!(lock(dir.path()), Lock::Taken(_)));
        assert!(matches!(lock(&dir.path().join("none")), Lock::Unavailable));
    }

    #[test]
    fn the_run_directory_of_the_environment_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(run_dir(Some(path), true).as_deref(), Some(dir.path()));
        assert_ne!(
            run_dir(Some("/nonexistent"), false).as_deref(),
            Some(Path::new("/nonexistent"))
        );
    }
}
