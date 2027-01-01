// SPDX-License-Identifier: GPL-3.0-or-later
//! The databases of the metadata, `netdata-meta.db` and `context-meta.db`, and the thread that writes them.
//!
//! - Needs: the cache directory, `[sqlite]`, and the answer of storage to "has this metric samples?" ([`DimensionData`]).
//! - Gives: [`Metadata`], from which the model and the contexts load archived hosts and charts, and to which they submit
//!   changes. [`pending`] stores what the model marked as changed.
//! - Start: before the model. Stop: the writer in [`Step::Metadata`], after everything that submits; the databases in
//!   [`Step::Databases`], contexts first, as that connection has the other file attached.
//! - Health has tables of its own in the first database, which it writes itself: [`Metadata::database`].

pub mod pending;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nd_base::DbMode;
use nd_log::fatal;
use nd_metadata::{
    AgentEvent, DimensionData, Error, Limits, Maintenance, Reader, Store, Write, Writer,
    WriterOptions,
};
use nd_sqlite::{Config, Counters, CountersSnapshot, Database, Location, open_context, open_meta};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::built;
use crate::frame::{FOR_THE_REST, Parts};
use crate::settings::{self, Settings};
use crate::shutdown::{Left, Step};
use crate::status::StatusFile;

/// For a disk that takes nothing at the stop. One that gets on has all the time there is, as in [`super::storage`].
const PATIENCE: Duration = Duration::from_secs(30);
/// Changes that may wait. [`pending`] stays far below it, so there is always room for what the others submit.
const CAPACITY: usize = 1 << 20;
const CLOSE_PATIENCE: Duration = Duration::from_secs(5);
/// What the last writes leave of the time of a stop: for their commit, which may stall on a busy disk, for the close of the
/// databases, which optimizes them and copies their logs, and for what follows. With less than this left, the databases
/// are not closed: the next start replays their logs.
const RESERVE: Duration = Duration::from_secs(30);
/// Last writes that begin late get this much, as they may be few, but never up to the very end.
const LATE: Duration = Duration::from_secs(5);

/// How long the last writes may take when `left` is left of the stop.
fn time_to_flush(left: Left) -> Duration {
    let late = left.share(LATE).min(left.without(FOR_THE_REST));
    left.without(RESERVE).max(late)
}

pub struct Metadata {
    store: Arc<Store>,
    writer: Arc<Writer>,
    /// `netdata-meta.db`.
    database: Arc<Database>,
    counters: Arc<Counters>,
    /// Connections that nobody uses now.
    readers: Mutex<Vec<Reader>>,
    /// The databases are files. Those in memory know nothing of an earlier run.
    has_files: bool,
}

struct Opened {
    meta: Arc<Database>,
    context: Arc<Database>,
    counters: Arc<Counters>,
    has_files: bool,
}

/// Contexts that are forgotten at the end.
fn in_memory(config: &Config) -> Option<Database> {
    let config = Config {
        location: Location::Memory,
        settings: config.settings.clone(),
        counters: config.counters.clone(),
    };
    let opened = open_context(&config);
    opened
        .inspect_err(|e| tracing::error!("Cannot keep the contexts in memory: {e}"))
        .ok()
}

fn open(config: &Config, needed: bool) -> Option<Opened> {
    if let Err(e) = nd_sqlite::init_library() {
        fatal!("Cannot set up SQLite: {e}");
    }
    let meta = match open_meta(config) {
        Ok(meta) => Arc::new(meta),
        Err(e) if needed => fatal!("Failed to initialize SQLite metadata database: {e}"),
        Err(e) => {
            tracing::warn!(
                "Failed to initialize SQLite metadata database: {e}; continuing without it since memory mode is not \
                 dbengine"
            );
            return None;
        }
    };
    let context = match open_context(config) {
        Ok(context) => context,
        Err(e) => {
            tracing::error!("Failed to initialize context metadata database: {e}");
            match e.database {
                Some(context) => *context,
                // only the contexts are missing then: they are made again from the charts
                None => in_memory(config)?,
            }
        }
    };
    Some(Opened {
        meta,
        context: Arc::new(context),
        counters: config.counters.clone(),
        has_files: matches!(config.location, Location::Directory(_)),
    })
}

/// Opens and migrates the databases, and starts their writer.
pub async fn start(
    parts: &mut Parts,
    settings: &Settings,
    status: &StatusFile,
    guid: Uuid,
    data: Arc<dyn DimensionData>,
) -> Arc<Metadata> {
    let sqlite = settings::sqlite::load(&settings.config);
    let journal_size_limit = sqlite.journal_size_limit;
    let config = Config::new(
        Location::Directory(settings.directories.cache.clone()),
        sqlite.clone(),
    );
    let needed = settings.db.mode == DbMode::DbEngine;
    let opened = tokio::task::spawn_blocking(move || {
        // everything else needs databases, so it gets some that nobody will miss
        open(&config, needed).or_else(|| open(&Config::new(Location::Memory, sqlite), true))
    });
    let Ok(Some(opened)) = opened.await else {
        fatal!("Cannot open the databases of the metadata");
    };
    let Opened {
        meta,
        context,
        counters,
        has_files,
    } = opened;

    let store = Arc::new(Store::new(meta.clone(), context.clone()));
    let limits = Limits {
        journal_size_limit,
        ..Limits::default()
    };
    let writer = Writer::start(
        store.clone(),
        WriterOptions {
            capacity: CAPACITY,
            data,
            maintenance: Some(Maintenance::new(limits, Instant::now())),
        },
    );
    let writer = match writer {
        Ok(writer) => Arc::new(writer),
        Err(e) => fatal!("Cannot start the thread that writes the metadata: {e}"),
    };
    let metadata = Arc::new(Metadata {
        store,
        writer,
        database: meta.clone(),
        counters,
        readers: Mutex::default(),
        has_files,
    });
    metadata.submit_or_log(vec![Write::MachineGuidChanged(guid)]);
    if let Some(value) = status.last_shutdown_ut() {
        metadata.submit_or_log(vec![event(AgentEvent::ShutdownTime, value)]);
    }

    let cut_short = Arc::new(AtomicBool::new(false));
    let was_cut_short = cut_short.clone();
    let readers = metadata.clone();
    parts.on_stop_with_time(Step::Databases, "databases", move |left| {
        readers.readers.lock().clear();
        if was_cut_short.load(Ordering::Relaxed) || left.without(RESERVE).is_zero() {
            tracing::warn!(
                "METADATA: the databases are not closed, there is no time for it. The next start replays their logs"
            );
            return;
        }
        for database in [context, meta] {
            // what stays open is replayed from its log at the next start, and is logged
            let _ = database.close(CLOSE_PATIENCE);
        }
    });
    let writer = metadata.writer.clone();
    parts.on_stop_with_time(Step::Metadata, "metadata", move |left| {
        let flush = time_to_flush(left);
        let mut ended = writer.shutdown_while_writing(PATIENCE, flush);
        if !ended.finished {
            // it writes nothing more, but what it is committing is lost when the daemon exits under it
            let commit = left.without(FOR_THE_REST).saturating_sub(flush);
            ended = writer.shutdown_while_writing(PATIENCE, commit);
        }
        if ended.dropped > 0 {
            tracing::error!("METADATA: {} changes were not stored", ended.dropped);
        }
        cut_short.store(!ended.finished || ended.dropped > 0, Ordering::Relaxed);
    });
    metadata
}

fn event(kind: AgentEvent, value: i64) -> Write {
    Write::AgentEvent {
        kind,
        version: built::VERSION.to_owned(),
        value,
    }
}

impl Metadata {
    /// `netdata-meta.db`. Who holds it makes the writer of the metadata wait.
    pub fn database(&self) -> &Arc<Database> {
        &self.database
    }

    /// How many changes wait for the writer.
    pub fn waiting(&self) -> usize {
        self.writer.waiting()
    }

    /// The writer, for who has to know how far it is.
    fn writer(&self) -> &Writer {
        &self.writer
    }

    /// Other databases of the daemon count here too.
    pub fn counters(&self) -> &Arc<Counters> {
        &self.counters
    }

    pub fn statistics(&self) -> CountersSnapshot {
        self.counters.snapshot()
    }

    /// Queues changes that can be made again: `failed` is told on the writing thread, or at once, when they are not stored.
    /// It must not wait.
    pub fn submit(&self, batch: Vec<Write>, failed: impl Fn(&Error) + Send + Sync + 'static) {
        let failed = Arc::new(failed);
        let later = failed.clone();
        let result = self.writer.submit(batch, move |stored| {
            if let Err(lost) = stored {
                later(&lost.error);
            }
        });
        if let Err(rejected) = result {
            tracing::debug!("METADATA: the queue takes no more: {rejected}");
            failed(&Error::Shutdown);
        }
    }

    /// Queues changes that nobody makes again when they are lost.
    pub fn submit_or_log(&self, batch: Vec<Write>) {
        self.submit(batch, |e| {
            tracing::error!("METADATA: cannot store a change: {e}");
        });
    }

    /// Reads the databases with a connection of its own. `None` when they are in memory: they have nothing to load.
    pub fn read<T>(
        &self,
        work: impl FnOnce(&Reader) -> Result<T, Error>,
    ) -> Option<Result<T, Error>> {
        if !self.has_files {
            return None;
        }
        let idle = self.readers.lock().pop();
        let reader = match idle.map_or_else(|| self.store.reader(), Ok) {
            Ok(reader) => reader,
            Err(e) => return Some(Err(e)),
        };
        let result = work(&reader);
        if result.is_ok() {
            self.readers.lock().push(reader);
        }
        Some(result)
    }

    /// Stores how long this start took, and tells the median of the last ones, if there are any.
    pub async fn start_time_median(self: &Arc<Self>, took: Duration) -> Option<Duration> {
        let took = i64::try_from(took.as_micros()).unwrap_or(i64::MAX);
        self.submit_or_log(vec![
            event(AgentEvent::StartTime, took),
            Write::PruneAgentEvents,
        ]);
        let this = self.clone();
        let read = tokio::task::spawn_blocking(move || {
            this.read(|reader| reader.agent_event_median(AgentEvent::StartTime))
        });
        let median = read.await.ok()??.ok()??;
        u64::try_from(median).ok().map(Duration::from_micros)
    }

    /// The medians of how long starts and stops took, in milliseconds.
    pub fn restart_times(&self) -> (u32, u32) {
        let median = |kind| {
            let read = self.read(|reader| reader.agent_event_median(kind));
            let us = read.and_then(Result::ok).flatten().unwrap_or(0);
            u32::try_from(us / 1000).unwrap_or(0)
        };
        (
            median(AgentEvent::StartTime),
            median(AgentEvent::ShutdownTime),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shutdown::DEADLINE;

    #[test]
    fn the_last_writes_leave_time_for_the_end() {
        for (left, expected) in [(135, 105), (40, 10), (32, 5), (20, 5), (12, 2), (10, 0)] {
            let given = time_to_flush(Left::new(Duration::from_secs(left), DEADLINE));
            assert_eq!(given, Duration::from_secs(expected), "{left} s left");
        }
    }
}
