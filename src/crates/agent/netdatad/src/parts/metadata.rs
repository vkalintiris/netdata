// SPDX-License-Identifier: GPL-3.0-or-later
//! The databases of the metadata, `netdata-meta.db` and `context-meta.db`, and the thread that writes them.
//!
//! - Needs: the cache directory, `[sqlite]`, and an answer to "has this metric samples?" ([`DimensionData`]).
//! - Gives: [`Store`], from which the model and the contexts load archived hosts and charts at the start; [`Writer`], to
//!   which the hooks of the model, contexts, health and streaming submit changes; the database for health, which has
//!   tables of its own in it.
//! - Start: before the model. Stop: the writer in [`Step::Metadata`], after everything that submits; the databases in
//!   [`Step::Databases`], contexts first, as that connection has the other file attached.
//! - To join: `AnyRetention` has to ask dbengine. Until then it says that everything has samples, so that the clean-up
//!   removes nothing.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nd_base::DbMode;
use nd_log::fatal;
use nd_metadata::{
    AgentEvent, DimensionData, DimensionRetention, Limits, Maintenance, Store, Write, Writer,
    WriterOptions,
};
use nd_sqlite::{Config, Database, Location, open_context, open_meta};
use uuid::Uuid;

use crate::built;
use crate::frame::Parts;
use crate::settings::{self, Settings};
use crate::shutdown::Step;
use crate::status::StatusFile;

/// How long the writer has for what waits. The watcher of the shutdown is there for a disk that hangs.
const PATIENCE: Duration = Duration::from_secs(60);
const CLOSE_PATIENCE: Duration = Duration::from_secs(5);

struct AnyRetention;

impl DimensionData for AnyRetention {
    fn retention(&self, _: Uuid) -> DimensionRetention {
        DimensionRetention::Stored
    }
}

pub struct Joined {
    pub store: Arc<Store>,
    pub writer: Arc<Writer>,
}

fn open(config: &Config, needed: bool) -> Option<(Arc<Database>, Arc<Database>)> {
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
            *e.database?
        }
    };
    Some((meta, Arc::new(context)))
}

/// Opens and migrates the databases, and starts their writer.
pub async fn start(
    parts: &mut Parts,
    settings: &Settings,
    status: &StatusFile,
    guid: Uuid,
) -> Joined {
    let sqlite = settings::sqlite(&settings.config);
    let journal_size_limit = sqlite.journal_size_limit;
    let config = Config::new(
        Location::Directory(settings.directories.cache.clone()),
        sqlite.clone(),
    );
    let needed = settings.db.mode == DbMode::DbEngine;
    let opened = tokio::task::spawn_blocking(move || {
        open(&config, needed).or_else(|| {
            // everything else needs databases, so it gets some that nobody will miss
            open(&Config::new(Location::Memory, sqlite), true)
        })
    });
    let Ok(Some((meta, context))) = opened.await else {
        fatal!("Cannot open the databases of the metadata");
    };

    let store = Arc::new(Store::new(meta.clone(), context.clone()));
    let limits = Limits {
        journal_size_limit,
        ..Limits::default()
    };
    let writer = Writer::start(
        store.clone(),
        WriterOptions {
            capacity: WriterOptions::CAPACITY,
            data: Arc::new(AnyRetention),
            maintenance: Some(Maintenance::new(limits, Instant::now())),
        },
    );
    let writer = match writer {
        Ok(writer) => Arc::new(writer),
        Err(e) => fatal!("Cannot start the thread that writes the metadata: {e}"),
    };
    let joined = Joined { store, writer };
    joined.submit(vec![Write::MachineGuidChanged(guid)]);
    if let Some(value) = status.last_shutdown_ut() {
        joined.submit(vec![event(AgentEvent::ShutdownTime, value)]);
    }

    parts.on_stop_blocking(Step::Databases, "databases", move || {
        for database in [context, meta] {
            // what stays open is replayed from its log at the next start, and is logged
            let _ = database.close(CLOSE_PATIENCE);
        }
    });
    let writer = joined.writer.clone();
    parts.on_stop_blocking(Step::Metadata, "metadata", move || {
        let ended = writer.shutdown(PATIENCE);
        if ended.dropped > 0 {
            tracing::error!("METADATA: {} changes were not stored", ended.dropped);
        }
    });
    joined
}

fn event(kind: AgentEvent, value: i64) -> Write {
    Write::AgentEvent {
        kind,
        version: built::VERSION.to_owned(),
        value,
    }
}

impl Joined {
    fn submit(&self, batch: Vec<Write>) {
        let result = self.writer.submit(batch, |stored| {
            if let Err(failed) = stored {
                tracing::error!(
                    "METADATA: cannot store what the start changed: {}",
                    failed.error
                );
            }
        });
        if let Err(e) = result {
            tracing::error!("METADATA: cannot store what the start changed: {e}");
        }
    }

    /// Stores how long this start took, and tells the median of the last ones, if there are any.
    pub async fn start_time_median(&self, took: Duration) -> Option<Duration> {
        let took = i64::try_from(took.as_micros()).unwrap_or(i64::MAX);
        self.submit(vec![
            event(AgentEvent::StartTime, took),
            Write::PruneAgentEvents,
        ]);
        let store = self.store.clone();
        let read = tokio::task::spawn_blocking(move || {
            store.reader()?.agent_event_median(AgentEvent::StartTime)
        });
        let median = read.await.ok()?.ok()??;
        u64::try_from(median).ok().map(Duration::from_micros)
    }
}
