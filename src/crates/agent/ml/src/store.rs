// SPDX-License-Identifier: GPL-3.0-or-later
//! ml.db, as another crate implements it with SQLite.
//!
//! The statements and the columns of a row are in [`nd_ml_core::storage`], and what to do with a corrupt database in
//! [`nd_ml_core::dbfile`]. C daemons read the same file.

use nd_base::Seconds;
use nd_ml_core::storage::ModelRow;
use uuid::Uuid;

/// The database did not do it. The store logs why.
///
/// C: `netdata_database_load_models()` tells the same two apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// This time: the database was busy, or a statement failed. Later calls may succeed.
    Failed,
    /// Until the next start: ml.db was never opened, is closed, or is damaged ([`DbFiles::is_unusable`]).
    ///
    /// [`DbFiles::is_unusable`]: nd_ml_core::dbfile::DbFiles::is_unusable
    Unavailable,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed => f.write_str("ml.db failed"),
            Self::Unavailable => f.write_str("ml.db is not available"),
        }
    }
}

impl std::error::Error for StoreError {}

/// A model to write: `SQL_ADD_MODEL` with `dimension` and `row`, then `SQL_DELETE_MODELS` with `dimension` and
/// `delete_before`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NewModel {
    pub dimension: Uuid,
    pub row: ModelRow,
    pub delete_before: Seconds,
}

/// `SQL_PRUNE_MODELS`: rows of any dimension that start before `after`, at most `limit` of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prune {
    pub after: Seconds,
    pub limit: u64,
}

/// One transaction. On failure it is rolled back.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// In the order of installation, so that the newer of two models of a dimension is written last.
    pub models: Vec<NewModel>,
    pub prune: Option<Prune>,
}

/// ml.db, for the whole daemon. Both calls block: [`crate::Trainer`] makes them from its workers and from the
/// callers of [`crate::Trainer::load_models`] and [`crate::Trainer::flush`], several at a time.
///
/// An implementation gives every SQLite result code to [`DbFiles::check`], logs its failures, and waits for a busy
/// database no longer than SQLite is set to. A database that is unusable gives [`StoreError::Unavailable`], anything
/// else that goes wrong [`StoreError::Failed`].
///
/// [`DbFiles::check`]: nd_ml_core::dbfile::DbFiles::check
pub trait ModelStore: Send + Sync {
    /// `SQL_LOAD_MODELS`: the newest `limit` rows of `dimension` that start at `after` or later, the oldest of them
    /// first. No rows is not an error. After [`StoreError::Failed`] the dimension is asked for again when its turn
    /// to train comes.
    fn load(
        &self,
        dimension: &Uuid,
        after: Seconds,
        limit: u32,
    ) -> Result<Vec<ModelRow>, StoreError>;

    /// Writes a batch in one transaction, all of it or nothing: for each model in order `SQL_ADD_MODEL` and
    /// `SQL_DELETE_MODELS`, then `SQL_PRUNE_MODELS` if asked, whose limit may be 0. The models of a failed batch
    /// are not offered again: they stay in memory, and the next training writes new ones.
    fn store(&self, batch: &Batch) -> Result<(), StoreError>;
}
