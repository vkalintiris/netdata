// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of ml.db and what happens to them when the database is corrupt.
//!
//! A corrupt database is not repaired: it is left alone, a sentinel file is created and the
//! next start renames the database away. Models are cheap to train again.
//!
//! C: `ml_db_mark_corrupt()` in `ml/ml.cc` and `ml_init()` in `ml/ml_public.cc`.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const DB_NAME: &str = "ml.db";
const SENTINEL_NAME: &str = ".ml.db.delete";

const SQLITE_CORRUPT: i32 = 11;
const SQLITE_NOTADB: i32 = 26;

/// What became of the sentinel file.
#[derive(Debug)]
pub enum Sentinel {
    Created,
    /// Something is at its path already. The next start acts on it just the same.
    AlreadyPresent,
    /// The operator has to remove ml.db.
    Failed(io::Error),
}

/// What an SQLite result code means for ml.db.
#[derive(Debug)]
pub enum Corruption {
    No,
    /// The database was given up on before this call.
    AlreadyKnown,
    /// This call gave up on the database.
    Found(Sentinel),
}

/// What to do about ml.db at startup.
#[derive(Debug)]
pub enum Startup {
    /// Open the database at [`DbFiles::db_path`].
    Open,
    /// The corrupt database was renamed to this path. Open a fresh one.
    Quarantined(PathBuf),
    /// Renaming failed, so the same database gets opened again. C logs it.
    QuarantineFailed {
        error: io::Error,
        sentinel: Sentinel,
    },
    /// The sentinel cannot be removed. Run without a database: it is marked unusable.
    Skip(io::Error),
}

/// The files of ml.db in the cache directory, and whether the database is usable.
#[derive(Debug)]
pub struct DbFiles {
    cache_dir: PathBuf,
    unusable: AtomicBool,
}

fn create_sentinel(path: &Path) -> Sentinel {
    // create_new refuses to follow a symlink planted at the path.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(_) => Sentinel::Created,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Sentinel::AlreadyPresent,
        Err(e) => Sentinel::Failed(e),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

impl DbFiles {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            unusable: AtomicBool::new(false),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.cache_dir.join(DB_NAME)
    }

    fn sentinel_path(&self) -> PathBuf {
        self.cache_dir.join(SENTINEL_NAME)
    }

    /// Whether no more SQL should be run on the database.
    pub fn is_unusable(&self) -> bool {
        self.unusable.load(Ordering::Relaxed)
    }

    /// Call with the result code of every SQLite operation on ml.db, extended or not.
    pub fn check(&self, rc: i32) -> Corruption {
        if !matches!(rc & 0xff, SQLITE_CORRUPT | SQLITE_NOTADB) {
            return Corruption::No;
        }
        if self.unusable.swap(true, Ordering::Relaxed) {
            return Corruption::AlreadyKnown;
        }
        Corruption::Found(create_sentinel(&self.sentinel_path()))
    }

    /// Acts on the sentinel of an earlier run. Call once, before opening the database.
    /// `now_usec` names the renamed database.
    pub fn startup(&self, now_usec: u64) -> Startup {
        let sentinel = self.sentinel_path();

        // Removing is also the existence check. Without it the database must stay: else
        // every start would rename the fresh one.
        match fs::remove_file(&sentinel) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Startup::Open,
            Err(e) => {
                self.unusable.store(true, Ordering::Relaxed);
                return Startup::Skip(e);
            }
        }

        let db = self.db_path();
        let bad = with_suffix(&db, &format!(".bad.{now_usec}"));
        let outcome = match fs::rename(&db, &bad) {
            Ok(()) => Startup::Quarantined(bad),
            Err(e) if e.kind() == ErrorKind::NotFound => Startup::Open,
            Err(error) => {
                return Startup::QuarantineFailed {
                    error,
                    sentinel: create_sentinel(&sentinel),
                };
            }
        };

        for suffix in ["-wal", "-shm"] {
            // They may not exist.
            let _ = fs::remove_file(with_suffix(&db, suffix));
        }
        outcome
    }
}
