// SPDX-License-Identifier: GPL-3.0-or-later
//! `ml.db`: the trained models of machine learning.
//!
//! The threads that train store what they have in batches, and a dimension that comes back loads its own. A model that is lost is
//! trained again, so a damaged file is not repaired: the next start gives it another name and makes a new one.
use crate::{
    database::Database,
    failure::Failure,
    interface::{Model, Stored},
    loose, told,
    work::Work,
};
use rusqlite::{Row, params};
use std::{
    fs,
    io::{Error, ErrorKind},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicI64, Ordering},
    time::Duration,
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

/// How long the end of the Agent waits for a thread that uses the file.
const PATIENCE: Duration = Duration::from_secs(3);

/// The file. There is one value for the life of the Agent.
pub struct Models {
    database: Database,
    /// A file that tells the next start that `ml.db` is damaged.
    mark: PathBuf,
    /// It is damaged, and nothing asks it any more.
    is_damaged: AtomicBool,
    shrink_after_s: AtomicI64,
}

impl Models {
    /// Opens the one in this directory, after it set a damaged one aside. When that does not work, nothing is stored or loaded.
    pub fn open(directory: &Path, now_us: u64) -> Self {
        let models = Self {
            database: Database::new(directory.join("ml.db")),
            mark: directory.join(".ml.db.delete"),
            is_damaged: AtomicBool::new(false),
            shrink_after_s: AtomicI64::new(0),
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
        let tables = models.database.open(VERSION, |work| work.run(TABLE, []));
        // the log has what does not work
        let _ = models.noted(tables);
        models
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
    ) -> Stored {
        if self.usable().is_err() {
            return Stored::No;
        }
        let mut is_open = false;
        let result = self.noted(self.database.write(|writer| {
            let result = writer.write(|work| {
                let result = write(work, models, keep_s, prune_before_s, prune_most);
                is_open = result.is_err() && work.is_in_transaction();
                result
            });
            if result != Err(Failure::Damaged)
                && now_s >= self.shrink_after_s.load(Ordering::Relaxed)
            {
                let next_s = now_s.saturating_add(SHRINK_EVERY_S);
                self.shrink_after_s.store(next_s, Ordering::Relaxed);
                // The models are stored all the same.
                let _ = self.noted(writer.shrink());
            }
            result
        }));
        match result {
            Ok(()) => Stored::Yes,
            Err(Failure::Failed) if is_open => Stored::RolledBack,
            Err(_) => Stored::No,
        }
    }

    /// Gives the newest `most` models of a dimension that begin at `after_s` or later to `visit`, the oldest of them first.
    pub fn load(
        &self,
        dimension: &[u8; 16],
        after_s: i64,
        most: usize,
        mut visit: impl FnMut(Model),
    ) -> Result<(), Failure> {
        self.usable()?;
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

    /// Nothing is stored or loaded from now on.
    pub fn close(&self) {
        self.database.close(PATIENCE);
    }

    fn usable(&self) -> Result<(), Failure> {
        match self.is_damaged.load(Ordering::Relaxed) {
            true => Err(Failure::Damaged),
            false => Ok(()),
        }
    }

    /// Leaves the mark for the next start, if this is a damage.
    fn noted<T>(&self, result: Result<T, Failure>) -> Result<T, Failure> {
        let is_damaged = matches!(result, Err(Failure::Damaged));
        if is_damaged && !self.is_damaged.swap(true, Ordering::Relaxed) {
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
