// SPDX-License-Identifier: GPL-3.0-or-later
//! The empty files that tell the next start that a database is damaged.

use rusqlite::ffi;
use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

pub(crate) const META_RECOVER: &str = ".netdata-meta.db.recover";
pub(crate) const META_DELETE: &str = ".netdata-meta.db.delete";
pub(crate) const ML_DELETE: &str = ".ml.db.delete";
pub(crate) const ALERTS_DELETE: &str = ".alerts.db.delete";

pub(crate) enum Marker {
    Meta(Meta),
    Ml(Ml),
    /// `alerts.db`: only marked, and set aside by the next open.
    Alerts(Option<PathBuf>),
}

pub(crate) struct Meta {
    /// None for a database in memory, which has no file to recover.
    dir: Option<PathBuf>,
    state: Mutex<MetaState>,
}

#[derive(Default)]
struct MetaState {
    marked: bool,
    failure_logged: bool,
}

/// `ml.db` only holds models, so it is never recovered, only replaced.
pub(crate) struct Ml {
    dir: Option<PathBuf>,
    unusable: AtomicBool,
}

impl Marker {
    pub(crate) fn meta(dir: Option<PathBuf>) -> Self {
        Self::Meta(Meta {
            dir,
            state: Mutex::default(),
        })
    }

    pub(crate) fn ml(dir: Option<PathBuf>) -> Self {
        Self::Ml(Ml {
            dir,
            unusable: AtomicBool::new(false),
        })
    }

    pub(crate) fn alerts(dir: Option<PathBuf>) -> Self {
        Self::Alerts(dir)
    }

    pub(crate) fn is_unusable(&self) -> bool {
        matches!(self, Self::Ml(ml) if ml.unusable.load(Relaxed))
    }

    /// A step of a statement failed with `code`.
    pub(crate) fn step_failed(&self, code: i32) {
        if code != ffi::SQLITE_CORRUPT && code != ffi::SQLITE_NOTADB {
            return;
        }
        match self {
            Self::Meta(meta) => {
                // once per process; a failed write is retried by the next corrupt step
                let mut state = meta.state.lock().unwrap_or_else(PoisonError::into_inner);
                if state.marked || meta.dir.is_none() {
                    return;
                }
                let action = if code == ffi::SQLITE_CORRUPT {
                    "recovered"
                } else {
                    "reset"
                };
                state.marked = meta.mark(code);
                if state.marked {
                    tracing::error!(
                        "SQLite reported error {code} on the metadata database; it will be {action} on the next start"
                    );
                } else if !state.failure_logged {
                    state.failure_logged = true;
                    tracing::error!(
                        "SQLite reported error {code} on the metadata database, but it could not be marked"
                    );
                }
            }
            Self::Ml(ml) => ml.mark(code),
            Self::Alerts(dir) => {
                let Some(dir) = dir else { return };
                match create_new(&dir.join(ALERTS_DELETE)) {
                    Ok(()) => tracing::warn!(
                        "SQLite reported error {code} on alerts.db; it will be set aside"
                    ),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(error) => tracing::error!(
                        "SQLite reported error {code} on alerts.db, but it could not be marked ({error})"
                    ),
                }
            }
        }
    }

    /// An initialization statement failed. `Some(created)` for the metadata database.
    pub(crate) fn init_failed(&self, code: i32) -> Option<bool> {
        match self {
            Self::Meta(meta) => Some(meta.mark(code)),
            Self::Ml(_) | Self::Alerts(_) => None,
        }
    }

    /// `db_execute()` failed: it only asks for recovery.
    pub(crate) fn execute_failed(&self, code: i32) {
        match self {
            Self::Meta(meta) => {
                if code == ffi::SQLITE_CORRUPT {
                    meta.mark(code);
                }
            }
            Self::Ml(_) | Self::Alerts(_) => self.step_failed(code),
        }
    }
}

impl Meta {
    fn mark(&self, code: i32) -> bool {
        let Some(dir) = &self.dir else { return false };
        let name = if code == ffi::SQLITE_CORRUPT {
            META_RECOVER
        } else {
            META_DELETE
        };
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(dir.join(name))
            .is_ok()
    }
}

impl Ml {
    fn mark(&self, code: i32) {
        // latched first, so that nobody keeps hitting the bad file even if the marker cannot be written
        if self.unusable.swap(true, Relaxed) {
            return;
        }
        let Some(dir) = &self.dir else { return };
        match create_new(&dir.join(ML_DELETE)) {
            Ok(()) => tracing::warn!(
                "ML: ml.db reported corruption (rc={code}); it will be quarantined at the next start and the \
                 stored models lost"
            ),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                tracing::warn!(
                    "ML: ml.db reported corruption (rc={code}); it is already marked for quarantine"
                )
            }
            Err(error) => tracing::error!(
                "ML: ml.db reported corruption (rc={code}) but it could not be marked ({error}); remove ml.db \
                 manually"
            ),
        }
    }

    /// Records corruption found before there is a connection.
    pub(crate) fn mark_if_corrupt(&self, code: i32) {
        if code == ffi::SQLITE_CORRUPT || code == ffi::SQLITE_NOTADB {
            self.mark(code);
        }
    }
}

/// Never follows or truncates what is already there.
pub(crate) fn create_new(path: &std::path::Path) -> io::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map(drop)
}

/// Removing it is also the test for its presence.
pub(crate) fn consume(path: &std::path::Path) -> bool {
    fs::remove_file(path).is_ok()
}
