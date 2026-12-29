// SPDX-License-Identifier: GPL-3.0-or-later
//! A file that stays open as long as the Agent runs, for any number of threads.
use crate::{
    connection::{File, Reader, Writer},
    failure::Failure,
    told,
    work::Work,
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError},
    thread::sleep,
    time::{Duration, Instant},
};

/// One connection writes, and another one reads meanwhile. The threads take turns on each.
pub(crate) struct Database {
    file: Arc<File>,
    writer: Mutex<Option<Writer>>,
    /// None too if the file has no WAL: a reader would keep the writer out, so all take turns on that one.
    reader: Mutex<Option<Reader>>,
}

impl Database {
    /// Nothing is opened yet.
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            file: File::new(path),
            writer: Mutex::default(),
            reader: Mutex::default(),
        }
    }

    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// Opens it, and makes it when there is none. `prepare` makes the tables.
    pub(crate) fn open(
        &self,
        version: u32,
        prepare: impl FnOnce(&Work<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let writer = self.file.write(version, None)?;
        prepare(&writer.work())?;
        // after the tables: a reader keeps the writer from making them
        let reader = writer.has_wal()?.then(|| self.file.read()).transpose()?;
        *turn(&self.reader) = reader;
        *turn(&self.writer) = Some(writer);
        Ok(())
    }

    /// Waits until no other thread writes.
    pub(crate) fn write<T>(
        &self,
        work: impl FnOnce(&mut Writer) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        work(turn(&self.writer).as_mut().ok_or(Failure::Closed)?)
    }

    /// Waits until no other thread reads. It sees what is committed.
    pub(crate) fn read<T>(
        &self,
        work: impl FnOnce(&Work<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        if let Some(reader) = &*turn(&self.reader) {
            return work(&reader.work());
        }
        self.write(|writer| work(&writer.work()))
    }

    /// From now on nothing is read or written. A connection that a thread does not give back within `patience` stays open.
    pub(crate) fn close(&self, patience: Duration) {
        let until = Instant::now() + patience;
        // the last one that closes moves the WAL into the file, which a reader cannot
        let reader = turn_until(&self.reader, until);
        let writer = turn_until(&self.writer, until);
        let (Some(mut reader), Some(mut writer)) = (reader, writer) else {
            let name = self.file.name();
            told::warning(&format!("SQL: {name}: it is still in use and stays open"));
            return;
        };
        *reader = None;
        if let Some(writer) = writer.take() {
            // the log has what does not work
            let _ = writer.work().run_once("PRAGMA optimize");
        }
    }
}

fn turn<T>(connection: &Mutex<T>) -> MutexGuard<'_, T> {
    // SQLite ends the transaction of a thread that panicked
    connection.lock().unwrap_or_else(PoisonError::into_inner)
}

fn turn_until<T>(connection: &Mutex<T>, until: Instant) -> Option<MutexGuard<'_, T>> {
    loop {
        match connection.try_lock() {
            Ok(connection) => return Some(connection),
            Err(TryLockError::Poisoned(connection)) => return Some(connection.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() >= until => return None,
            Err(TryLockError::WouldBlock) => sleep(Duration::from_millis(10)),
        }
    }
}
