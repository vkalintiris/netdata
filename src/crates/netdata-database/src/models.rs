// SPDX-License-Identifier: GPL-3.0-or-later
//! `ml.db`: the trained models of machine learning.
//!
//! The threads that train store what they have in batches, and a dimension that comes back loads its own. A model that is lost is
//! trained again, so a damaged file is not repaired: the next start gives it another name and makes a new one.
use crate::{
    database::{Database, turn, turn_until},
    failure::Failure,
    interface::{Closing, Model},
    loose, told,
    work::Work,
};
use rusqlite::{Row, params};
use std::{
    fs,
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

const VERSION: u32 = 2;

const TABLE: &str = concat!(
    "CREATE TABLE IF NOT EXISTS models(",
    "    dim_id BLOB, after INT, before INT,",
    "    min_dist REAL, max_dist REAL,",
    "    c00 REAL, c01 REAL, c02 REAL, c03 REAL, c04 REAL, c05 REAL,",
    "    c10 REAL, c11 REAL, c12 REAL, c13 REAL, c14 REAL, c15 REAL,",
    "    PRIMARY KEY(dim_id, after)",
    ");"
);

const SHRINK_EVERY_S: i64 = 60;

/// A file that could not be opened is tried again for those who load after so much time. Each try can take a second.
const OPEN_EVERY_US: u64 = 10_000_000;

/// So long after the first try they ask again. Then the models are trained anew.
const ASK_AGAIN_FOR_US: u64 = 300_000_000;

/// How long the end of the Agent waits for a thread that uses the file.
const PATIENCE: Duration = Duration::from_secs(3);

/// The file. There is one value for the life of the Agent.
pub struct Models {
    database: Database,
    /// A file that tells the next start that `ml.db` is damaged.
    mark: PathBuf,
    /// It is damaged, and nothing asks it any more.
    is_damaged: AtomicBool,
    /// `None` when there is nothing more to open.
    unopened: Mutex<Option<Unopened>>,
    shrink_after_s: AtomicI64,
    /// The Agent ends: what is stored now does nothing else that needs the disk.
    is_last: AtomicBool,
}

/// When the file was tried, by the clock that nobody sets.
#[derive(Clone, Copy)]
struct Unopened {
    first_us: u64,
    last_us: u64,
}

impl Models {
    /// Opens the one in this directory, after it set a damaged one aside. When that does not work, for example because another program
    /// holds the lock, [`Models::store`] and [`Models::load`] try it again.
    pub fn open(directory: &Path, now_us: u64) -> Self {
        let models = Self {
            database: Database::new(directory.join("ml.db")),
            mark: directory.join(".ml.db.delete"),
            is_damaged: AtomicBool::new(false),
            unopened: Mutex::default(),
            shrink_after_s: AtomicI64::new(0),
            is_last: AtomicBool::new(false),
        };
        match fs::remove_file(&models.mark) {
            Ok(()) => models.set_aside(now_us),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                // Each later start would set a good file aside, so the damaged one is left alone.
                let mark = models.mark.display();
                told::error(&format!(
                    "ML: cannot remove {mark}: {error}. ml.db is damaged and not used, and no model is stored. Remove both files."
                ));
                models.is_damaged.store(true, Ordering::Relaxed);
                return models;
            }
        }
        // the log has what does not work
        if models.try_to_open().is_err() {
            let now_us = told::monotonic_us();
            *turn(&models.unopened) = Some(Unopened {
                first_us: now_us,
                last_us: now_us,
            });
        }
        models
    }

    fn try_to_open(&self) -> Result<(), Failure> {
        let file = self.database.file();
        self.noted(file.write().and_then(|writer| {
            writer.set_up(VERSION, None)?;
            writer.work().run(TABLE, [])?;
            self.database.begin(writer);
            Ok(())
        }))
    }

    /// Opens it if it is not open. `can_wait`: the caller comes often, so not each time.
    fn opened(&self, can_wait: bool) -> Result<(), Failure> {
        let mut unopened = turn(&self.unopened);
        self.usable()?;
        let Some(tried) = unopened.as_mut() else {
            return Ok(());
        };
        let now_us = told::monotonic_us();
        if can_wait && now_us.saturating_sub(tried.first_us) > ASK_AGAIN_FOR_US {
            return Err(Failure::Closed);
        }
        if can_wait && now_us.saturating_sub(tried.last_us) < OPEN_EVERY_US {
            return Err(Failure::NotOpenYet);
        }
        let opened = self.try_to_open();
        tried.last_us = told::monotonic_us();
        match opened {
            Ok(()) => {
                told::info("ML: ml.db is open now.");
                *unopened = None;
                Ok(())
            }
            Err(Failure::Failed) => Err(Failure::NotOpenYet),
            Err(failure) => Err(failure),
        }
    }

    /// Stores a batch, all of it or nothing. A model replaces the one of its dimension with the same `after`, and those of its
    /// dimension that end more than `keep_s` before it are deleted. Then up to `prune_most` models of all dimensions are deleted
    /// that begin before `prune_before_s`.
    pub fn store(
        &self,
        models: &[Model],
        keep_s: i64,
        prune_before_s: i64,
        prune_most: u32,
        now_s: i64,
    ) -> Result<(), Failure> {
        self.opened(false)?;
        let is_last = self.is_last.load(Ordering::Relaxed);
        self.noted(self.database.write(|writer| {
            if is_last {
                // without it, the last batch is stored all the same
                let _ = writer.work().run_once("PRAGMA wal_autocheckpoint=0");
            }
            let result =
                writer.write(|work| write(work, models, keep_s, prune_before_s, prune_most));
            if !is_last
                && !result.is_err_and(Failure::is_of_the_file)
                && now_s >= self.shrink_after_s.load(Ordering::Relaxed)
            {
                let next_s = now_s.saturating_add(SHRINK_EVERY_S);
                self.shrink_after_s.store(next_s, Ordering::Relaxed);
                // The models are stored all the same.
                let _ = self.noted(writer.shrink());
            }
            result
        }))
    }

    /// From now on [`Models::store`] neither copies the log into the file nor gives free pages back: on a slow disk that takes long.
    pub fn store_only(&self) {
        self.is_last.store(true, Ordering::Relaxed);
    }

    /// Gives the newest `most` models of a dimension that begin at `after_s` or later to `visit`, the oldest of them first.
    pub fn load(
        &self,
        dimension: &[u8; 16],
        after_s: i64,
        most: usize,
        mut visit: impl FnMut(Model),
    ) -> Result<(), Failure> {
        self.opened(true)?;
        self.noted(self.database.read(|work| {
            work.each(
                "SELECT * FROM (SELECT after, before, min_dist, max_dist, c00, c01, c02, c03, c04, c05, c10, c11, c12, c13, c14, c15 \
                 FROM models WHERE dim_id = ? AND after >= ? ORDER BY after DESC LIMIT ?) ORDER BY after",
                params![dimension, after_s, i64::try_from(most).unwrap_or(i64::MAX)],
                |row| {
                    visit(model(*dimension, row));
                    true
                },
            )
        }))
    }

    /// Nothing is stored or loaded from now on. `most`: for the disk.
    pub fn close(&self, most: Duration) -> Closing {
        // else a thread is at the opening now, and may use the file after this
        let is_known = match turn_until(&self.unopened, Instant::now() + PATIENCE) {
            Some(mut unopened) => {
                *unopened = None;
                true
            }
            None => false,
        };
        match self.database.close(PATIENCE, most) {
            Closing::Done if !is_known => Closing::InUse,
            closing => closing,
        }
    }

    fn usable(&self) -> Result<(), Failure> {
        match self.is_damaged.load(Ordering::Relaxed) {
            true => Err(Failure::Damaged),
            false => Ok(()),
        }
    }

    /// Leaves the mark for the next start, if this is a damage.
    fn noted<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        let is_damaged = |result: &Result<T, Failure>| {
            let failure = result.as_ref().err();
            failure.is_some_and(|failure| failure.is_of_the_file())
        };
        if is_damaged(&result) && !self.is_damaged.swap(true, Ordering::Relaxed) {
            match self.leave_mark() {
                Ok(()) => told::warning(
                    "ML: ml.db is damaged and not used any more. The next start of the Agent makes a new one, and all models are trained again.",
                ),
                Err(error) => {
                    let mark = self.mark.display();
                    told::error(&format!(
                        "ML: ml.db is damaged and not used any more. Remove it: the next start of the Agent will not do it, \
                         because {mark} cannot be made: {error}"
                    ));
                }
            }
        }
        result
    }

    fn leave_mark(&self) -> Result<(), Error> {
        let mut options = fs::OpenOptions::new();
        // a new one: with a link of this name somebody could have the Agent empty another file
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&self.mark) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => Err(error),
            _ => Ok(()),
        }
    }

    /// The new name has the time, so that no earlier one is lost.
    fn set_aside(&self, now_us: u64) {
        let path = self.database.file().path();
        let to = path.with_file_name(format!("ml.db.bad.{now_us}"));
        match fs::rename(path, &to) {
            Ok(()) => {
                let to = to.display();
                told::warning(&format!(
                    "ML: ml.db was damaged and is {to} now. Look at it or remove it."
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                let next = match self.leave_mark() {
                    Ok(()) => "The next start tries again.",
                    Err(_) => "Remove it.",
                };
                told::error(&format!(
                    "ML: ml.db is damaged and cannot get another name: {error}. {next}"
                ));
                return;
            }
        }
        for end in ["-wal", "-shm"] {
            let _ = fs::remove_file(path.with_file_name(format!("ml.db{end}")));
        }
    }
}

fn model(dimension: [u8; 16], row: &Row<'_>) -> Model {
    let mut model = Model {
        dimension,
        after: loose::integer(row, 0),
        before: loose::integer(row, 1),
        min_dist: loose::real(row, 2),
        max_dist: loose::real(row, 3),
        ..Model::default()
    };
    let centers = model.centers.as_flattened_mut();
    for (column, value) in (4..).zip(centers) {
        *value = loose::real(row, column);
    }
    model
}

fn write(
    work: &Work<'_>,
    models: &[Model],
    keep_s: i64,
    prune_before_s: i64,
    prune_most: u32,
) -> Result<(), Failure> {
    for model in models {
        let c = model.centers.as_flattened();
        work.run(
            "INSERT OR REPLACE INTO models (dim_id, after, before, min_dist, max_dist, \
             c00, c01, c02, c03, c04, c05, c10, c11, c12, c13, c14, c15) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                model.dimension,
                model.after,
                model.before,
                model.min_dist,
                model.max_dist,
                c[0],
                c[1],
                c[2],
                c[3],
                c[4],
                c[5],
                c[6],
                c[7],
                c[8],
                c[9],
                c[10],
                c[11]
            ],
        )?;
        let oldest_s = model.before.saturating_sub(keep_s);
        work.run(
            "DELETE FROM models WHERE dim_id = ? AND before < ?",
            params![model.dimension, oldest_s],
        )?;
    }
    if prune_most > 0 {
        work.run(
            "DELETE FROM models WHERE rowid IN (SELECT rowid FROM models WHERE after < ? LIMIT ?)",
            (prune_before_s, prune_most),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
