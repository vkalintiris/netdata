// SPDX-License-Identifier: GPL-3.0-or-later
//! Files that stay open as long as the Agent runs, for any number of threads.
use crate::{
    connection::{File, Reader, Writer},
    failure::Failure,
    interface::Cache,
    told,
    turns::{Haste, Turn, Turns},
    work::Work,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread::sleep,
    time::{Duration, Instant},
};

/// How many connections wait for the next thread that reads. Each has a cache of some megabytes.
const MOST_IDLE: usize = 2;

/// One connection writes, for which the threads take turns. Who reads has another one.
pub(crate) struct Database {
    writer: Mutex<Option<Writer>>,
    /// Without a WAL a reader would keep the writer out, so all take turns on that one.
    has_wal: AtomicBool,
    readers: Readers,
    /// Of all who write the file, when not only this does.
    turns: Option<&'static Turns>,
}

impl Database {
    /// Nothing is opened yet.
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            writer: Mutex::default(),
            has_wal: AtomicBool::new(false),
            readers: Readers::new(path),
            turns: None,
        }
    }

    /// For a file that others write too, in the same process.
    pub(crate) fn with_turns(path: PathBuf, turns: &'static Turns) -> Self {
        let turns = Some(turns);
        Self {
            turns,
            ..Self::new(path)
        }
    }

    pub(crate) fn file(&self) -> &Arc<File> {
        self.readers.file()
    }

    pub(crate) fn readers(&self) -> &Readers {
        &self.readers
    }

    /// Opens it, and makes it when there is none. `prepare` makes the tables. A file that is there can be used also after a
    /// failure, for example when the disk is full.
    pub(crate) fn open(
        &self,
        version: u32,
        prepare: impl FnOnce(&Work<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let writer = self.readers.file.write()?;
        let set_up = writer.set_up(version, None);
        let prepared = set_up.and_then(|()| prepare(&writer.work()));
        self.begin(writer);
        prepared
    }

    /// Uses this connection from now on.
    pub(crate) fn begin(&self, writer: Writer) {
        let has_wal = writer.has_wal().unwrap_or(false);
        self.has_wal.store(has_wal, Ordering::Release);
        *turn(&self.writer) = Some(writer);
    }

    /// Waits until no other thread writes.
    pub(crate) fn write<T>(
        &self,
        work: impl FnOnce(&mut Writer) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let _turn = self.turn(Haste::Urgent)?;
        self.in_turn(work)
    }

    /// As [`Database::write`], for a thread that has the turn. A transaction can stay open after `work`.
    pub(crate) fn in_turn<T>(
        &self,
        work: impl FnOnce(&mut Writer) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        work(turn(&self.writer).as_mut().ok_or(Failure::Closed)?)
    }

    /// Whether somebody waits for the turn who is not patient.
    pub(crate) fn turn_is_wanted(&self) -> bool {
        self.turns.is_some_and(Turns::is_wanted)
    }

    /// Waits for the turn. `None` when nobody else writes the file.
    pub(crate) fn turn(&self, haste: Haste) -> Result<Option<Turn<'static>>, Failure> {
        let Some(turns) = self.turns else {
            return Ok(None);
        };
        let Some(turn) = turns.turn(haste) else {
            // It would wait for itself, for ever.
            let name = self.file().name();
            told::error(&format!(
                "SQL: {name}: this thread writes already, on another connection"
            ));
            return Err(Failure::Failed);
        };
        Ok(Some(turn))
    }

    /// Sees what is committed. `work` MUST NOT use this database for anything else.
    pub(crate) fn read<T>(
        &self,
        work: impl FnOnce(&Work<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        if self.has_wal.load(Ordering::Acquire) {
            return self.readers.read(work);
        }
        self.write(|writer| work(&writer.work()))
    }

    /// `None` while a thread writes, or when it is closed.
    pub(crate) fn cache(&self) -> Option<Cache> {
        let writer = turn_until(&self.writer, Instant::now())?;
        writer.as_ref().map(Writer::cache)
    }

    /// The connection that writes, when no thread uses it and none is between two parts of a transaction.
    fn writer_until(&self, until: Instant) -> Option<MutexGuard<'_, Option<Writer>>> {
        loop {
            let writer = turn_until(&self.writer, until)?;
            if !writer.as_ref().is_some_and(Writer::is_in_transaction) {
                return Some(writer);
            }
            drop(writer);
            if Instant::now() >= until {
                return None;
            }
            sleep(Duration::from_millis(10));
        }
    }

    /// From now on nothing is read or written. When a thread needs longer than `patience` to end its work, the file stays open.
    pub(crate) fn close(&self, patience: Duration) {
        let until = Instant::now() + patience;
        // the last one that closes moves the WAL into the file, which a reader cannot
        let are_closed = self.readers.close(until);
        let writer = self.writer_until(until);
        let (true, Some(mut writer)) = (are_closed, writer) else {
            let name = self.file().name();
            told::warning(&format!("SQL: {name}: it is still in use and stays open"));
            return;
        };
        // who closes a file with others last does it
        if let Some(writer) = writer.take()
            && self.turns.is_none()
        {
            // the log has what does not work
            let _ = writer.work().run_once("PRAGMA optimize");
        }
    }
}

/// Connections that read a file, as many as there are threads that do.
pub(crate) struct Readers {
    file: Arc<File>,
    connections: Mutex<Connections>,
    is_back: Condvar,
}

#[derive(Default)]
struct Connections {
    idle: Vec<Reader>,
    in_use: usize,
    is_closed: bool,
}

impl Readers {
    /// Nothing is opened yet.
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            file: File::new(path),
            connections: Mutex::default(),
            is_back: Condvar::new(),
        }
    }

    fn file(&self) -> &Arc<File> {
        &self.file
    }

    /// `work` sees what was committed before its first statement began. It may read more here, on another connection.
    pub(crate) fn read<T>(
        &self,
        work: impl FnOnce(&Work<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let mut taken = self.take()?;
        let reader = match &mut taken.reader {
            Some(reader) => reader,
            none => none.insert(self.file.read()?),
        };
        work(&reader.work())
    }

    fn take(&self) -> Result<Taken<'_>, Failure> {
        let mut connections = turn(&self.connections);
        if connections.is_closed {
            return Err(Failure::Closed);
        }
        connections.in_use += 1;
        let reader = connections.idle.pop();
        let readers = self;
        Ok(Taken { readers, reader })
    }

    /// Whether all of them are closed at `until`. Those that are not close when their thread ends its work.
    pub(crate) fn close(&self, until: Instant) -> bool {
        let mut connections = turn(&self.connections);
        connections.is_closed = true;
        connections.idle.clear();
        let patience = until.saturating_duration_since(Instant::now());
        let waited = self
            .is_back
            .wait_timeout_while(connections, patience, |connections| connections.in_use > 0);
        let (connections, _) = waited.unwrap_or_else(PoisonError::into_inner);
        connections.in_use == 0
    }
}

/// The connection of one thread.
struct Taken<'a> {
    readers: &'a Readers,
    reader: Option<Reader>,
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        let mut reader = self.reader.take();
        let mut connections = turn(&self.readers.connections);
        if !connections.is_closed && connections.idle.len() < MOST_IDLE {
            connections.idle.extend(reader.take());
        }
        drop(connections);
        // before it counts as given back: whoever waits in `close` closes the writer after it
        drop(reader);
        turn(&self.readers.connections).in_use -= 1;
        self.readers.is_back.notify_all();
    }
}

pub(crate) fn turn<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    // SQLite ends the transaction of a thread that panicked
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn turn_until<T>(what: &Mutex<T>, until: Instant) -> Option<MutexGuard<'_, T>> {
    loop {
        match what.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(guard)) => return Some(guard.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() >= until => return None,
            Err(TryLockError::WouldBlock) => sleep(Duration::from_millis(10)),
        }
    }
}

#[cfg(test)]
mod tests;
