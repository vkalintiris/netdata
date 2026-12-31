// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-meta.db`: the nodes, their charts, and the alerts.
//!
//! [`crate::nodes`], [`crate::charts`], [`crate::scan`], [`crate::health`] and [`crate::events`] have the functions for what is stored.
use crate::{
    checkpoints::Checkpoints,
    connection::{File, Writer},
    database::{Database, turn},
    events::Medians,
    failure::Failure,
    interface::{Cache, Care, Closing},
    told,
    turns::{Haste, Turn},
    work::Work,
};
mod opening;
mod repair;
mod tables;

pub(crate) use opening::Trouble;
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// How long the end of the Agent waits for a thread that uses the file.
const PATIENCE: Duration = Duration::from_secs(3);

/// SQLite copies the log after so many pages, unless a thread does it.
const PAGES: i32 = 1000;

const NAME: &str = "netdata-meta.db";

/// The next start of the Agent repairs the file if there is one with this name.
const RECOVER: &str = ".netdata-meta.db.recover";

/// The next start of the Agent sets the file aside if there is one with this name.
const DELETE: &str = ".netdata-meta.db.delete";

/// In memory, for all connections of the process.
const FOR_TESTS: &str = "file:/netdata-meta.db?vfs=memdb";

static OF_AGENT: RwLock<Option<Arc<Meta>>> = RwLock::new(None);

/// For a test that opens that of the Agent. There is none at first, and no other such test runs until the value goes.
#[cfg(test)]
pub(crate) fn without_that_of_the_agent() -> std::sync::MutexGuard<'static, ()> {
    static ONE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let alone = turn(&ONE_TEST);
    *OF_AGENT.write().unwrap_or_else(PoisonError::into_inner) = None;
    alone
}

/// That of the Agent.
pub fn of_agent() -> Result<Arc<Meta>, Failure> {
    let meta = OF_AGENT.read().unwrap_or_else(PoisonError::into_inner);
    meta.clone().ok_or(Failure::Closed)
}

/// Opens that of the Agent, in place of an earlier one.
pub(crate) fn open_of_agent(directory: Option<&Path>) -> Result<(), Trouble> {
    let meta = Meta::open(directory);
    let (meta, result) = match meta {
        Ok(meta) => (Some(Arc::new(meta)), Ok(())),
        Err(trouble) => (None, Err(trouble)),
    };
    *OF_AGENT.write().unwrap_or_else(PoisonError::into_inner) = meta;
    result
}

/// Returns whether this build can do it with this file. The log has whether it worked.
pub(crate) fn care(directory: &Path, care: Care) -> bool {
    let file = File::new(directory.join(NAME));
    let path = file.path().display();
    if let Err(trouble @ Trouble::TooOld { .. }) = opening::look(&file) {
        told::error(&format!("SQL: {path}: {trouble}"));
        return false;
    }
    let (sql, what) = match care {
        Care::Repair => return repair::repair(&file),
        Care::Compact => ("VACUUM", "making it smaller"),
        Care::Analyze => ("ANALYZE", "counting what is in it"),
    };
    told::info(&format!("SQL: {path}: {what}"));
    // the log has what does not work
    let _ = file.write().and_then(|writer| writer.work().run_once(sql));
    true
}

/// The file, whose tables are there.
pub struct Meta {
    database: Database,
    /// `None`: SQLite copies the log.
    checkpoints: Arc<Mutex<Option<Arc<Checkpoints>>>>,
    /// Nobody copies the log any more.
    keeps_log: Arc<AtomicBool>,
    is_marked: AtomicBool,
    medians: Medians,
}

impl Meta {
    /// Opens the one in this directory, with all of its tables. Without a directory it is one for tests, in memory.
    pub(crate) fn open(directory: Option<&Path>) -> Result<Self, Trouble> {
        let path = match directory {
            Some(directory) => directory.join(NAME),
            None => FOR_TESTS.into(),
        };
        let meta = Self {
            database: Database::new(path),
            checkpoints: Arc::default(),
            keeps_log: Arc::default(),
            is_marked: AtomicBool::new(false),
            medians: Medians::default(),
        };
        let checkpoints = Arc::clone(&meta.checkpoints);
        let keeps_log = Arc::clone(&meta.keeps_log);
        let has_to_copy = move |pages: i32| {
            if keeps_log.load(Ordering::Relaxed) {
                return false;
            }
            let checkpoints = turn(&checkpoints).clone();
            checkpoints.map_or(pages >= PAGES, |thread| thread.committed(pages.into()))
        };
        if directory.is_some() {
            opening::mend(meta.file());
        }
        let mut writer = match opening::open(meta.file()) {
            Ok(writer) => writer,
            Err(trouble) => {
                let is_marked = meta.mark(trouble.failure());
                return Err(trouble.with_mark(is_marked));
            }
        };
        // the log has why SQLite copies the log itself then
        let _ = writer.after_commit(has_to_copy);
        meta.database.begin(writer);
        Ok(meta)
    }

    pub(crate) fn file(&self) -> &Arc<File> {
        self.database.file()
    }

    /// All that `work` writes is one transaction, and is stored when this returns `Ok`. Otherwise nothing is.
    pub(crate) fn write<T>(
        &self,
        work: impl FnOnce(&Work<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let result = self.database.write(|writer| writer.write(work));
        self.noting_damage(result)
    }

    /// The turn of a thread that writes much, a part in each turn. Waits for it, and before it until the log is short.
    pub(crate) fn patient_turn(&self) -> Result<Turn, Failure> {
        if let Some(checkpoints) = self.checkpoints() {
            checkpoints.wait();
        }
        self.database.turn(Haste::Patient)
    }

    /// For a thread that has the turn. A transaction can stay open after `work`.
    pub(crate) fn in_turn<T>(
        &self,
        work: impl FnOnce(&mut Writer) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        self.noting_damage(self.database.in_turn(work))
    }

    /// Whether somebody waits for the turn who is not patient.
    pub(crate) fn turn_is_wanted(&self) -> bool {
        self.database.turn_is_wanted()
    }

    /// Sees what is committed. `work` MUST NOT use this file for anything else.
    pub(crate) fn read<T>(
        &self,
        work: impl FnOnce(&Work<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let result = self.database.read(work);
        self.noting_damage(result)
    }

    /// As [`Meta::read`], until `is_over`. What was read until then is no failure.
    pub(crate) fn read_until(
        &self,
        is_over: &dyn Fn() -> bool,
        work: impl FnOnce(&Work<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        self.read(|on| on.until(is_over, || work(on)))
    }

    /// As [`Meta::read`], but on a connection of its own in any case. So `work` can use this again, but without a WAL it may fail
    /// while somebody writes for long.
    pub(crate) fn read_beside<T>(
        &self,
        work: impl FnOnce(&Work<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let result = self.database.readers().read(work);
        self.noting_damage(result)
    }

    /// Gives a part of the free pages back to the disk, if there are many of them.
    pub(crate) fn shrink(&self) -> Result<(), Failure> {
        let result = self.database.write(|writer| writer.shrink());
        self.noting_damage(result)
    }

    /// Has a thread copy the log into the file from now on, if it has a log.
    pub(crate) fn start_checkpoints(&self) {
        // the log of the Agent has why there is no thread
        *turn(&self.checkpoints) = Checkpoints::start(self.file()).unwrap_or_default();
    }

    pub(crate) fn checkpoints(&self) -> Option<Arc<Checkpoints>> {
        turn(&self.checkpoints).clone()
    }

    /// Ends the thread. SQLite copies the log itself again, unless it is kept. Returns false when the thread needs too long.
    pub(crate) fn stop_checkpoints(&self) -> bool {
        let thread = turn(&self.checkpoints).take();
        thread.is_none_or(|thread| thread.stop(PATIENCE))
    }

    /// From now on nobody copies the log into the file until it is closed. It waits for nobody, also not for who has the turn.
    pub(crate) fn keep_log(&self) {
        self.keeps_log.store(true, Ordering::Relaxed);
        if let Some(thread) = self.checkpoints() {
            thread.end();
        }
    }

    pub(crate) fn keeps_log(&self) -> bool {
        self.keeps_log.load(Ordering::Relaxed)
    }

    /// `None` while a thread writes, or when it is closed.
    pub(crate) fn cache(&self) -> Option<Cache> {
        self.database.cache()
    }

    pub(crate) fn medians(&self) -> &Medians {
        &self.medians
    }

    /// Nothing is stored or read from now on. `most`: for the disk.
    pub(crate) fn close(&self, most: Duration) -> Closing {
        self.database.close(PATIENCE, most)
    }

    fn noting_damage<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        if let Err(failure) = result {
            self.mark(failure);
        }
        result
    }

    /// Has the next start repair a damaged file, or set it aside if it is none of SQLite. Returns whether it will, `None` if this is
    /// no such failure.
    fn mark(&self, failure: Failure) -> Option<bool> {
        let (name, what) = match failure {
            Failure::Damaged => (RECOVER, "repairs it"),
            Failure::NotADatabase => (DELETE, "makes a new one"),
            _ => return None,
        };
        if self.is_marked.swap(true, Ordering::Relaxed) {
            return Some(true);
        }
        let file = self.file();
        let mark = file.path().with_file_name(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let name = file.name();
        let marked = options.open(&mark);
        match &marked {
            Ok(_) => told::error(&format!(
                "SQL: {name} is damaged. The next start of the Agent {what}."
            )),
            Err(error) => {
                self.is_marked.store(false, Ordering::Relaxed);
                let mark = mark.display();
                told::error(&format!(
                    "SQL: {name} is damaged, and the next start of the Agent will not know it: {mark}: {error}"
                ));
            }
        }
        Some(marked.is_ok())
    }
}

#[cfg(any(test, feature = "agent-tests"))]
pub mod probe;

#[cfg(test)]
mod tests;
