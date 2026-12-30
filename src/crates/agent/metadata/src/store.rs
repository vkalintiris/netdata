// SPDX-License-Identifier: GPL-3.0-or-later
//! The two open databases and how a batch is stored in them.

use crate::{read::Reader, write::Write};
use nd_sqlite::{Conn, Database, ReaderError, Unavailable, rusqlite};
use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

/// So long a transaction gets at most: what it holds is lost when the daemon is killed.
const LONGEST_TURN: Duration = Duration::from_secs(1);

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
    /// The batch has a dimension of a chart that is not stored. It and what follows it in the batch is not stored.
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
        let meta = self.meta.open_reader()?;
        let context = match self.context.open_reader() {
            Ok(context) => Some(context),
            Err(ReaderError::Unavailable(Unavailable::InMemory)) => None,
            Err(e) => return Err(e.into()),
        };
        Ok(Reader::new(meta, context))
    }

    /// Stores a batch in the order given, what is for `context-meta.db` first. It takes as few transactions as others
    /// allow: after a moment it commits and lets those who wait for the database go first. So an error can leave the beginning of
    /// the batch stored; see [`Write`] for what can be applied again. Waits for the disk.
    pub fn apply(&self, batch: &[Write], data: &dyn DimensionData) -> Result<(), Error> {
        self.apply_while(batch, data, &|| true)
    }

    /// [`Self::apply`] that asks `go_on` after each change, and ends with [`Error::Shutdown`] when it says no before the
    /// last one. The changes until then are stored.
    pub(crate) fn apply_while(
        &self,
        batch: &[Write],
        data: &dyn DimensionData,
        go_on: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        // the context database first: what follows it can be repeated, an agent event cannot
        if batch.iter().any(Write::is_for_context_db) {
            let db = self.context.lock()?;
            db.transaction(|db| batch.iter().try_for_each(|write| write.apply_context(db)))?;
        }
        let done = self.in_turns(batch, go_on, |db, write| write.apply_meta(db, data))?;
        if done { Ok(()) } else { Err(Error::Shutdown) }
    }

    /// Does `work` in `netdata-meta.db` for each item, in transactions that end after a moment when somebody else waits. `false` when
    /// `go_on` said no before the last item.
    pub(crate) fn in_turns<T>(
        &self,
        items: impl IntoIterator<Item = T>,
        go_on: &dyn Fn() -> bool,
        mut work: impl FnMut(&Conn, T) -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let mut items = items.into_iter().peekable();
        let mut goes_on = true;
        while goes_on && items.peek().is_some() {
            let db = self.meta.lock_last()?;
            let begun = Instant::now();
            db.transaction(|db| {
                for item in items.by_ref() {
                    work(db, item)?;
                    goes_on = go_on();
                    if !goes_on || self.meta.is_turn_over(begun) || begun.elapsed() >= LONGEST_TURN
                    {
                        break;
                    }
                }
                Ok::<_, Error>(())
            })?;
        }
        Ok(items.peek().is_none())
    }
}
