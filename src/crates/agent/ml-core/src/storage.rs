// SPDX-License-Identifier: GPL-3.0-or-later
//! The contents of ml.db: its SQL, the row of a model and the age limits of the statements.
//!
//! This module does not access a database. C: the `db_models_*` statements and their
//! users in `ml/ml.cc`.

use nd_base::Seconds;

use crate::features::DIMS;
use crate::model::{Model, model_time_from_i64};

/// The `PRAGMA user_version` of ml.db.
pub const SCHEMA_VERSION: i32 = 2;

/// The migration to version 2. Run it only when [`needs_migration`] says so.
/// C: `database_ml_migrate_v1_v2` in `database/sqlite/sqlite_db_migration.c`.
pub const SQL_MIGRATE_V1_V2: [&str; 4] = [
    "PRAGMA journal_mode=delete",
    "PRAGMA journal_mode=WAL",
    "PRAGMA auto_vacuum=2",
    "VACUUM",
];

/// Whether to run [`SQL_MIGRATE_V1_V2`], given the two pragmas of the opened database. It
/// rewrites the whole file, so a database of the current version is never migrated.
///
/// C: `migrate_database()` and `do_ml_migration_v1_v2()` in
/// `database/sqlite/sqlite_db_migration.c`.
pub fn needs_migration(user_version: i32, auto_vacuum: i32) -> bool {
    user_version < SCHEMA_VERSION && auto_vacuum != 2
}

pub const SQL_CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS models(\
    \x20   dim_id BLOB, after INT, before INT,\
    \x20   min_dist REAL, max_dist REAL,\
    \x20   c00 REAL, c01 REAL, c02 REAL, c03 REAL, c04 REAL, c05 REAL,\
    \x20   c10 REAL, c11 REAL, c12 REAL, c13 REAL, c14 REAL, c15 REAL,\
    \x20   PRIMARY KEY(dim_id, after)\
    );";

/// Parameters: `dim_id` (16 byte blob), `after`, `before`, `min_dist`, `max_dist`, then the
/// 6 values of the first center and of the second. SQLite stores a NaN as NULL.
pub const SQL_ADD_MODEL: &str = "INSERT OR REPLACE INTO models(\
    \x20   dim_id, after, before,\
    \x20   min_dist, max_dist,\
    \x20   c00, c01, c02, c03, c04, c05,\
    \x20   c10, c11, c12, c13, c14, c15)\
    VALUES(\
    \x20   @dim_id, @after, @before,\
    \x20   @min_dist, @max_dist,\
    \x20   @c00, @c01, @c02, @c03, @c04, @c05,\
    \x20   @c10, @c11, @c12, @c13, @c14, @c15);";

/// Parameters: `dim_id`, [`load_after_cutoff`], the number of models per dimension. Rows
/// come oldest first, with the columns of [`ModelRow`] in order.
pub const SQL_LOAD_MODELS: &str = "SELECT after, before, min_dist, max_dist, \
    c00, c01, c02, c03, c04, c05, \
    c10, c11, c12, c13, c14, c15 FROM (\
    SELECT after, before, min_dist, max_dist, \
    c00, c01, c02, c03, c04, c05, \
    c10, c11, c12, c13, c14, c15 FROM models \
    WHERE dim_id = @dim_id AND after >= @after \
    ORDER BY after DESC LIMIT @n\
    ) ORDER BY after ASC;";

/// Parameters: `dim_id`, [`delete_before_cutoff`] of the model just stored.
pub const SQL_DELETE_MODELS: &str = "DELETE FROM models \
    WHERE dim_id = @dim_id AND before < @before;";

/// Parameters: [`prune_after_cutoff`], the most rows to delete.
pub const SQL_PRUNE_MODELS: &str = "DELETE FROM models \
    WHERE rowid IN (SELECT rowid FROM models WHERE after < @after LIMIT @n);";

/// The columns of a model, as SQLite's `column_int64` and `column_double` read them: a
/// NULL is 0.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ModelRow {
    pub after: i64,
    pub before: i64,
    pub min_dist: f64,
    pub max_dist: f64,
    pub centers: [[f64; DIMS]; 2],
}

impl From<&Model> for ModelRow {
    fn from(model: &Model) -> Self {
        Self {
            after: model.after.into(),
            before: model.before.into(),
            min_dist: model.min_dist,
            max_dist: model.max_dist,
            centers: model.centers,
        }
    }
}

impl ModelRow {
    /// `None` when a time does not fit a model. C logs such a row and skips it.
    pub fn to_model(&self) -> Option<Model> {
        Some(Model {
            after: model_time_from_i64(self.after)?,
            before: model_time_from_i64(self.before)?,
            min_dist: self.min_dist,
            max_dist: self.max_dist,
            centers: self.centers,
        })
    }
}

/// Models that start before this are not loaded.
pub fn load_after_cutoff(now: Seconds, models_per_dimension: u32, train_every: u32) -> Seconds {
    now - i64::from(models_per_dimension) * i64::from(train_every)
}

/// When `model` is stored, the models of its dimension that end before this are deleted.
pub fn delete_before_cutoff(model: &Model, models_per_dimension: u32, train_every: u32) -> Seconds {
    i64::from(model.before) - i64::from(models_per_dimension) * i64::from(train_every)
}

/// Models of any dimension that start before this are pruned.
pub fn prune_after_cutoff(now: Seconds, delete_models_older_than: u32) -> Seconds {
    now - i64::from(delete_models_older_than)
}
