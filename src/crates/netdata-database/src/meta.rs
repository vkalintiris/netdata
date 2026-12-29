// SPDX-License-Identifier: GPL-3.0-or-later
//! `netdata-meta.db`: the nodes, their charts, and the alerts. C still makes and writes a part of it, on a connection of its own.
//!
//! [`crate::charts`] and [`crate::health`] have the functions for what is stored.
use crate::{
    checkpoints::Checkpoints,
    connection::File,
    database::{Database, turn},
    failure::Failure,
    interface::Cache,
    told,
    turns::Turns,
    work::Work,
};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, LazyLock, Mutex, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// How long the end of the Agent waits for a thread that uses the file.
const PATIENCE: Duration = Duration::from_secs(3);

/// SQLite copies the log after so many pages, unless a thread does it.
const PAGES: i32 = 1000;

const NAME: &str = "netdata-meta.db";

/// In memory, for all connections of the process.
const FOR_TESTS: &str = "file:/netdata-meta.db?vfs=memdb";

/// The threads that want to write the file of the Agent, on any connection.
pub(crate) static TURNS: LazyLock<Turns> = LazyLock::new(Turns::default);

static OF_AGENT: RwLock<Option<Arc<Meta>>> = RwLock::new(None);

/// That of the Agent, which C opened.
pub fn of_agent() -> Result<Arc<Meta>, Failure> {
    let meta = OF_AGENT.read().unwrap_or_else(PoisonError::into_inner);
    meta.clone().ok_or(Failure::Closed)
}

/// Opens that of the Agent, in place of an earlier one.
pub(crate) fn open_of_agent(directory: Option<&Path>) {
    let meta = Meta::open(directory, &TURNS);
    let mut of_agent = OF_AGENT.write().unwrap_or_else(PoisonError::into_inner);
    *of_agent = Some(Arc::new(meta));
}

/// The file, whose tables are there.
pub struct Meta {
    database: Database,
    /// `None`: SQLite copies the log.
    checkpoints: Arc<Mutex<Option<Arc<Checkpoints>>>>,
    is_marked: AtomicBool,
}

impl Meta {
    /// Opens the one in this directory. Without a directory it is one for tests, in memory.
    pub(crate) fn open(directory: Option<&Path>, turns: &'static Turns) -> Self {
        let path = match directory {
            Some(directory) => directory.join(NAME),
            None => FOR_TESTS.into(),
        };
        let meta = Self {
            database: Database::with_turns(path, turns),
            checkpoints: Arc::default(),
            is_marked: AtomicBool::new(false),
        };
        let checkpoints = Arc::clone(&meta.checkpoints);
        let has_to_copy = move |pages: i32| {
            let checkpoints = turn(&checkpoints).clone();
            checkpoints.map_or(pages >= PAGES, |thread| thread.committed(pages.into()))
        };
        // the log has what does not work
        let _ = meta.database.join(has_to_copy);
        meta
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

    /// Has a thread copy the log into the file from now on. Returns whether one does.
    pub(crate) fn start_checkpoints(&self) -> bool {
        // the log has why
        let started = Checkpoints::start(self.file()).unwrap_or_default();
        let is_started = started.is_some();
        *turn(&self.checkpoints) = started;
        is_started
    }

    pub(crate) fn checkpoints(&self) -> Option<Arc<Checkpoints>> {
        turn(&self.checkpoints).clone()
    }

    /// Ends the thread. SQLite copies the log itself again.
    pub(crate) fn stop_checkpoints(&self) {
        let thread = turn(&self.checkpoints).take();
        if let Some(thread) = thread {
            thread.stop();
        }
    }

    /// `None` while a thread writes, or when it is closed.
    pub(crate) fn cache(&self) -> Option<Cache> {
        self.database.cache()
    }

    /// Nothing is stored or read here from now on. C may still use the file.
    pub(crate) fn close(&self) {
        self.database.close(PATIENCE);
    }

    fn noting_damage<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        if let Err(failure) = result {
            self.mark(failure);
        }
        result
    }

    /// Has the next start repair a damaged file, or set it aside if it is none of SQLite. C does that.
    fn mark(&self, failure: Failure) {
        let (name, what) = match failure {
            Failure::Damaged => (".netdata-meta.db.recover", "repairs it"),
            Failure::NotADatabase => (".netdata-meta.db.delete", "makes a new one"),
            _ => return,
        };
        if self.is_marked.swap(true, Ordering::Relaxed) {
            return;
        }
        let file = self.file();
        let mark = file.path().with_file_name(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let name = file.name();
        match options.open(&mark) {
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
    }
}

#[cfg(any(test, feature = "agent-tests"))]
pub mod probe;

#[cfg(test)]
mod tests;
