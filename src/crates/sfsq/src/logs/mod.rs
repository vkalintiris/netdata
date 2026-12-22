//! Multi-source log-query engine: a caller-preselected set of
//! time-overlapping sources plus a [`LogsQuery`] becomes one
//! [`LogsData`] — filter → facets / histogram → pagination → row
//! materialization. [`run`] (engine.rs) is the all-in-one local entry
//! point.
//!
//! One query semantics for two source kinds, handed over as one mixed
//! list ([`LogSource`]) the engine never pre-buckets:
//! - [`SfstCandidate`] — an indexed source: a sealed on-disk SFST, or
//!   an in-memory SFST indexed from a chunk of an active WAL's
//!   durable prefix; evaluated through the SFST engine.
//! - [`WalTail`] — an active WAL's most-recent records, not yet in any
//!   SFST; evaluated by a bounded row scan ([`WalScan`]) instead of an
//!   index.
//!
//! All sources interleave under one cursor order `(timestamp_ns,
//! file_seq, part, position)` ([`Cursor`]), so the statistics and the
//! row table reflect every source as if it were a single index.
//!
//! `run` composes two steps over one evaluation per source: step 1,
//! statistics (matched, facets, histogram, fields), is an aggregatable
//! monoid — [`LogsShard::evaluate`] produces a [`LogsShard`] per source,
//! [`LogsShard::merge`] folds them, so the query can fan out across
//! nodes; step 2, row materialization, needs that global order and folds
//! each source's page candidates ([`PageShard`]) into a bounded running
//! merge. `run` folds both as each source finishes, so what a query holds
//! does not grow with its source count.
//!
//! This is the query *mechanism*: it evaluates the sources it is
//! handed; which bytes become a sealed SFST, an in-memory chunk, or a
//! tail — and why the durable prefix is indexed while the tail is
//! scanned — is *policy*, resolved by the caller (the ledger). `run` is a
//! blocking call: opening and decompressing sources is its only I/O,
//! done on the engine's own worker threads while the caller (off any
//! async runtime thread) waits; plain Rust data in, plain Rust data out.
//!
//! # Module map
//!
//! - aggregate / merge — step 1: per-source statistics and the pure,
//!   order-independent cross-source folds.
//! - page — step 2: per-source page candidates ([`PageShard`]), the
//!   running page, and materialization.
//! - evaluate — one evaluation of one source: statistics and page
//!   candidates from one open (an SFST) or one row scan (a WAL tail).
//! - cursor — [`Cursor`] / [`Part`]: the order above, encoded as the
//!   opaque pagination string.
//! - filter — the filter of the new operations: [`LogsFilter`] validated
//!   into a [`FilterPlan`], evaluated per sealed file, indexed chunk or tail
//!   into per-condition matches ([`PartMatch`]). Not used by [`run`].
//! - fileset — the file set of one call of the new operations: the newest
//!   files of a window and the part of it they make exact
//!   ([`select_newest`]), and a taken file's parts ([`FileSource`]). Not used
//!   by [`run`].
//! - rows — the page-only walk of the new `rows` operation ([`RowsWalk`]):
//!   files in the page's direction, each tested against the page's boundary
//!   before it is read, rows by identity. Not used by [`run`].
//! - stats — the statistics of the new `stats` operation ([`StatsRun`]): the
//!   matches over time and the values of keys, in one pass over a call's
//!   files. Not used by [`run`].
//! - suggest — the completion of one key's values for the new `suggest`
//!   operation ([`SuggestWalk`]): the traces engine's suggestion mechanism
//!   with the logs rule for matching and order. Not used by [`run`].
//! - fields — the field names of the new `fields` operation
//!   ([`tally_fields`]): every file's names from its metadata, on the worker
//!   pool. Not used by [`run`].
//! - record — one record by its identity, whole ([`read_record`]), for the
//!   new `record` operation. Not used by [`run`].
//! - identity — [`RecordId`]: a record's identity, stable from a WAL's tail
//!   through its chunks to its sealed file, and [`FileRows`], which gives
//!   and finds it at each stage. Not used by [`run`].
//! - query / result — the neutral input ([`Anchor`], [`Direction`],
//!   [`LogsQueryBuilder`]) and output ([`LogsData`]) types.
//! - engine — [`run`] and the source model (the kinds above, plus
//!   [`Source`], the bytes provenance: sealed file or in-memory chunk
//!   image).
//! - open — log-and-degrade source opening; a sealed SFST is read with
//!   `pread` on demand, WAL tails are row-scanned.
//! - wal_scan — the tail's row-scan evaluator, contract-equal to the
//!   SFST engine.
//! - workers — the process-wide worker threads every query's sources are
//!   evaluated on, taking turns between the running queries.

mod aggregate;
mod cursor;
mod engine;
mod evaluate;
mod fields;
mod fileset;
mod filter;
mod identity;
pub(crate) mod merge;
mod open;
mod page;
mod pieces;
mod query;
mod record;
mod result;
mod rows;
mod stats;
mod suggest;
mod wal_scan;
mod workers;

pub use crate::suggest::DISPLAY_MAX_BYTES;
pub use aggregate::LogsShard;
pub use cursor::{Cursor, Part};
pub use engine::{LogSource, SfstCandidate, Source, WalTail, run};
pub use fields::{FieldsError, FieldsTally, TalliedField, tally_fields};
pub use fileset::{
    FileDesc, FileKind, FileSource, IndexedPart, ReadFieldsError, Selection, TailPart,
    files_for_budget, select_newest,
};
pub use filter::{
    Answered, At, Condition, ConditionMatch, FilterError, FilterErrorCode, FilterEvalError,
    FilterPlan, KeyKind, Level, LogsFilter, Operator, PartMatch, Text, TextMatch, TextScope,
    key_kind, level_of_number, level_of_text,
};
pub use identity::{FileRows, PartTimes, RecordId, RowAt};
pub use page::PageShard;
pub use pieces::{FetchPieces, Fetched, Lacking};
pub use query::{Anchor, Direction, LogsQuery, LogsQueryBuilder};
pub use record::{RecordError, read_record};
pub use result::LogsData;
pub use rows::{
    LogRow, RowLevel, RowScope, RowsAnchor, RowsCounts, RowsError, RowsPage, RowsQuery, RowsWalk,
    TimeSource,
};
pub use stats::{
    BucketCounts, KeyValues, Stats, StatsError, StatsQuery, StatsRun, TimelineAsk, TimelineCounts,
    Uncounted, first_call_files,
};
pub use suggest::{SuggestError, SuggestWalk, SuggestedValue, Suggestions, suggest_levels};
pub use wal_scan::{FlattenedScanError, RowColumns, WalScan};
pub use workers::worker_threads;
