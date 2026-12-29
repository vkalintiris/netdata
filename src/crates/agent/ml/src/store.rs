// SPDX-License-Identifier: GPL-3.0-or-later
//! ml.db, as another crate implements it with SQLite.
//!
//! The statements and the columns of a row are in [`nd_ml_core::storage`], and what to do with a corrupt database in
//! [`nd_ml_core::dbfile`]. C daemons read the same file.

use nd_base::Seconds;
use nd_ml_core::storage::ModelRow;
use uuid::Uuid;

/// The database did not do it. The store logs why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreError;

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ml.db failed")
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

pub trait ModelStore: Send + Sync {
    /// `SQL_LOAD_MODELS` with `dimension`, `after` and `limit`: the rows, oldest first.
    fn load(
        &self,
        dimension: &Uuid,
        after: Seconds,
        limit: u32,
    ) -> Result<Vec<ModelRow>, StoreError>;
    fn store(&self, batch: &Batch) -> Result<(), StoreError>;
}
