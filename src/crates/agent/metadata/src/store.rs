// SPDX-License-Identifier: GPL-3.0-or-later
//! The two open databases and how a batch is stored in them.

use crate::{read::Reader, write::Write};
use nd_sqlite::{Database, ReaderError, Unavailable, rusqlite};
use std::{fmt, sync::Arc};
use uuid::Uuid;

/// What the storage engine says about the data of a dimension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DimensionRetention {
    /// There is data, or there may be: dbengine is off and its files are on disk. Also the answer for a metric
    /// that is open for collection and has no points yet.
    Stored,
    /// dbengine has no data for it.
    Gone,
    /// There is no dbengine and there are none of its files. A dimension that the daemon frees can be removed,
    /// but the periodic clean-up leaves the others alone.
    NoEngine,
}

/// The storage engine, as far as the databases care. It is asked while the writer of the metadata database is
/// held, so it must not use the [`Store`].
///
/// A metric that is open for collection and has no points yet must be answered with
/// [`DimensionRetention::Stored`]: on [`DimensionRetention::Gone`] the clean-up removes a dimension that is in use.
pub trait DimensionData: Send + Sync {
    fn retention(&self, dimension: Uuid) -> DimensionRetention;
}

/// Why something was not read or stored.
#[derive(Debug)]
pub enum Error {
    Unavailable(Unavailable),
    Sqlite(rusqlite::Error),
    /// The writer stopped before it got to the batch.
    Shutdown,
    /// The batch has a dimension of a chart that is not stored. Nothing of it is in `netdata-meta.db`.
    MissingChart {
        chart: Uuid,
        dimension: Uuid,
    },
    /// Storing the batch panicked, in [`DimensionData`] or below it.
    Panicked,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(why) => why.fmt(f),
            Self::Sqlite(error) => error.fmt(f),
            Self::Shutdown => f.write_str("the daemon is stopping"),
            Self::MissingChart { chart, dimension } => {
                write!(f, "chart {chart} of dimension {dimension} is not stored")
            }
            Self::Panicked => f.write_str("storing the batch panicked"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Unavailable> for Error {
    fn from(why: Unavailable) -> Self {
        Self::Unavailable(why)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<ReaderError> for Error {
    fn from(error: ReaderError) -> Self {
        match error {
            ReaderError::Unavailable(why) => Self::Unavailable(why),
            ReaderError::Sqlite(error) => Self::Sqlite(error),
        }
    }
}

/// `netdata-meta.db` and `context-meta.db`.
pub struct Store {
    pub(crate) meta: Arc<Database>,
    pub(crate) context: Arc<Database>,
}

impl Store {
    /// The databases stay shared: health works on the first one too, and the daemon closes them.
    pub fn new(meta: Arc<Database>, context: Arc<Database>) -> Self {
        Self { meta, context }
    }

    /// Connections of its own for loading, which do not keep the writer waiting. Not for databases in memory.
    pub fn reader(&self) -> Result<Reader, Error> {
        Ok(Reader::new(
            self.meta.open_reader()?,
            self.context.open_reader()?,
        ))
    }

    /// Stores a batch, in one transaction for each database, in the order given. An error can leave the part for
    /// `context-meta.db` stored; see [`Write`] for what can be applied again. Waits for the disk.
    pub fn apply(&self, batch: &[Write], data: &dyn DimensionData) -> Result<(), Error> {
        // the context database first: what follows it can be repeated, an agent event cannot
        if batch.iter().any(Write::is_for_context_db) {
            let db = self.context.lock()?;
            db.transaction(|db| batch.iter().try_for_each(|write| write.apply_context(db)))?;
        }
        if batch
            .iter()
            .any(|write| !matches!(write, Write::Context { .. }))
        {
            let db = self.meta.lock()?;
            db.transaction(|db| {
                batch
                    .iter()
                    .try_for_each(|write| write.apply_meta(db, data))
            })?;
        }
        Ok(())
    }
}
