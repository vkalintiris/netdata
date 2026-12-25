//! Pure-Rust systemd journal reader and writer.
//!
//! This crate provides a public Rust layer over the `journal-*` crates, which
//! do the low-level file parsing. It adds byte-safe entries, directory reading,
//! export/JSON formatting, and a libsystemd-style facade.

mod boots;
mod indexed_snapshot;
pub use indexed_snapshot::{
    CapturedValue, IndexedSnapshot, IndexedSnapshotOptions, SnapshotControl, SnapshotEntry,
    SnapshotMetadata,
};

mod directory;
mod explorer;
mod export;
mod facade;
pub mod netdata;
mod page;
mod parse;
mod reader_helpers;
mod sealed_verify;
mod verify_graph;

pub use directory::{DirectoryReader, directory_files, unique_files};
pub use explorer::{
    ExplorerComparison, ExplorerControl, ExplorerFieldMode, ExplorerFilter, ExplorerFtsPattern,
    ExplorerHistogram, ExplorerHistogramBucket, ExplorerProgress, ExplorerQuery, ExplorerResult,
    ExplorerRow, ExplorerSampling, ExplorerStats, ExplorerStopReason, ExplorerStrategy,
};
pub use export::{
    EntryEncoder, EntryOutputOptions, export_entry, export_entry_bytes, format_entry_text,
    is_printable_text, json_entry,
};
pub use page::ExplorerPage;
pub use parse::{ParseError, ParsedCursor, parse_cursor, parse_match_bytes, parse_match_string};
pub use sealed_verify::{
    VerificationKey, parse_verification_key, verify_file, verify_file_with_key, verify_index,
};

use ouroboros::self_referencing;
use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use directory::DirectoryEntryKey;
#[cfg(test)]
use directory::is_journal_file_name;
use reader_helpers::*;
#[cfg(test)]
use sealed_verify::{
    COMPACT_DATA_OBJECT_HEADER_SIZE, DATA_OBJECT_HEADER_SIZE, HEADER_MIN_SIZE,
    INCOMPATIBLE_COMPACT, OBJECT_HEADER_SIZE, OBJECT_TYPE_DATA, OBJECT_TYPE_TAG, align8,
};

pub use facade::{
    ERR_END_OF_ENTRIES, ERR_INVALID_CURSOR, ERR_NO_ENTRY, ERR_UNSUPPORTED, Error as FacadeError,
    OutputMode, SdJournal, SdJournalAddConjunction, SdJournalAddDisjunction, SdJournalAddMatch,
    SdJournalClose, SdJournalEnumerateAvailableData, SdJournalEnumerateAvailableUnique,
    SdJournalEnumerateField, SdJournalEnumerateFields, SdJournalFlushMatches, SdJournalGetCursor,
    SdJournalGetData, SdJournalGetEntry, SdJournalGetMonotonicUsec, SdJournalGetRealtimeUsec,
    SdJournalGetSeqnum, SdJournalListBoots, SdJournalListBootsWithOptions, SdJournalNext,
    SdJournalNextSkip, SdJournalOpen, SdJournalOpenDirectory, SdJournalOpenDirectoryPath,
    SdJournalOpenDirectoryPathWithOptions, SdJournalOpenDirectoryWithOptions, SdJournalOpenFile,
    SdJournalOpenFilePath, SdJournalOpenFilePathWithOptions, SdJournalOpenFilePaths,
    SdJournalOpenFilePathsWithOptions, SdJournalOpenFileWithOptions, SdJournalOpenFiles,
    SdJournalOpenFilesWithOptions, SdJournalOpenPath, SdJournalPrevious, SdJournalPreviousSkip,
    SdJournalProcessOutput, SdJournalQueryUnique, SdJournalQueryUniqueState,
    SdJournalRecoveryStatuses, SdJournalRestartData, SdJournalRestartFields,
    SdJournalRestartUnique, SdJournalSeekCursor, SdJournalSeekCursorDirection, SdJournalSeekHead,
    SdJournalSeekRealtimeUsec, SdJournalSeekTail, SdJournalSetOutputMode, SdJournalTestCursor,
    SdJournalVisitUniqueValues,
};
pub use journal_core::error::JournalError;
use journal_core::file::ExperimentalMmapStrategy;
pub use journal_core::file::{
    BucketUtilization, Compression, Direction, EntryItemsType, FieldNamePolicy, HashableObject,
    HeaderCompatibleFlags, HeaderIncompatibleFlags, JournalFile, JournalReader, Location, Mmap,
    RecoveryReason, RecoveryStatus, WindowManagerStats,
};
use journal_core::file::{CurrentRowMetadata, CurrentRowView};
pub use journal_log_writer::{
    Config, EntryTimestamps, Log, LogLifecycleEvent, LogLifecycleObserver, RetentionPolicy,
    RootRetentionFile, RootRetentionInventory, RootRetentionResult, RotationPolicy, WriterError,
    inspect_root_retention,
};
pub use journal_registry::{Origin, Source};

pub type Result<T> = std::result::Result<T, SdkError>;

#[derive(Debug)]
pub enum SdkError {
    Journal(JournalError),
    InvalidPath(String),
    InvalidCursor(String),
    NoEntry,
    Cancelled,
    DecompressionFailed(String),
    Unsupported(&'static str),
    VerificationError(String),
}

impl fmt::Display for SdkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Journal(err) => write!(f, "{err}"),
            Self::InvalidPath(path) => write!(f, "invalid path: {path}"),
            Self::InvalidCursor(cursor) => write!(f, "invalid cursor: {cursor}"),
            Self::Cancelled => write!(f, "operation cancelled"),
            Self::NoEntry => write!(f, "no entry at current position"),
            Self::DecompressionFailed(err) => write!(f, "decompression failed: {err}"),
            Self::Unsupported(op) => write!(f, "unsupported operation: {op}"),
            Self::VerificationError(msg) => {
                write!(f, "journal verification failed: corrupt file: {msg}")
            }
        }
    }
}

impl std::error::Error for SdkError {}

impl From<JournalError> for SdkError {
    fn from(err: JournalError) -> Self {
        Self::Journal(err)
    }
}

impl From<std::io::Error> for SdkError {
    fn from(err: std::io::Error) -> Self {
        Self::Journal(JournalError::Io(err))
    }
}

#[derive(Debug, Clone)]
pub struct Field {
    pub name: String,
    pub value: Vec<u8>,
}

impl Field {
    pub fn new(name: &str, value: &str) -> Self {
        Self {
            name: name.to_string(),
            value: value.as_bytes().to_vec(),
        }
    }

    pub fn with_bytes(name: &str, value: Vec<u8>) -> Self {
        Self {
            name: name.to_string(),
            value,
        }
    }

    pub fn payload(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(self.name.len() + 1 + self.value.len());
        payload.extend_from_slice(self.name.as_bytes());
        payload.push(b'=');
        payload.extend_from_slice(&self.value);
        payload
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReaderBounds {
    /// Systemd-style mutable reader bounds.
    ///
    /// The reader keeps a cached file size and refreshes it only when a read
    /// would go beyond the cached end of file, matching libsystemd's active
    /// journal behavior without a metadata syscall on every object read.
    Live,
    /// Immutable reader bounds.
    ///
    /// The reader fixes the file size at open time, like
    /// `SD_JOURNAL_ASSUME_IMMUTABLE`, for polling/query consumers that do not
    /// need to observe appends during the current scan.
    Snapshot,
}

pub const DEFAULT_READER_WINDOW_SIZE: u64 = 32 * 1024 * 1024;

impl Default for ReaderBounds {
    fn default() -> Self {
        Self::Live
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaderOptions {
    pub window_size: u64,
    pub bounds: ReaderBounds,
    mmap_strategy: ExperimentalMmapStrategy,
}

impl Default for ReaderOptions {
    fn default() -> Self {
        Self {
            window_size: DEFAULT_READER_WINDOW_SIZE,
            bounds: ReaderBounds::Live,
            mmap_strategy: ExperimentalMmapStrategy::Windowed,
        }
    }
}

impl ReaderOptions {
    pub fn live() -> Self {
        Self::default()
    }

    pub fn snapshot() -> Self {
        Self {
            bounds: ReaderBounds::Snapshot,
            ..Self::default()
        }
    }

    pub fn with_window_size(mut self, window_size: u64) -> Self {
        self.window_size = window_size;
        self
    }

    pub fn with_bounds(mut self, bounds: ReaderBounds) -> Self {
        self.bounds = bounds;
        self
    }

    #[doc(hidden)]
    pub fn with_experimental_mmap_strategy(mut self, strategy: ExperimentalMmapStrategy) -> Self {
        self.mmap_strategy = strategy;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawField<'a> {
    pub name: &'a [u8],
    pub value: &'a [u8],
}

impl RawField<'_> {
    pub fn payload(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(self.name.len() + 1 + self.value.len());
        payload.extend_from_slice(self.name);
        payload.push(b'=');
        payload.extend_from_slice(self.value);
        payload
    }

    pub fn name_str(&self) -> Option<&str> {
        std::str::from_utf8(self.name).ok()
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Convenience map for UTF-8 field names. RAW-mode files may contain field
    /// names that are not valid UTF-8; use `raw_fields()` or `get_raw_values()`
    /// when byte-identical field-name identity matters.
    pub fields: HashMap<String, Vec<u8>>,
    /// Convenience repeated-value map for UTF-8 field names.
    pub field_values: HashMap<String, Vec<Vec<u8>>>,
    /// Full on-disk DATA payloads as `FIELD=value` bytes.
    pub payloads: Vec<Vec<u8>>,
    pub seqnum: u64,
    pub realtime: u64,
    pub monotonic: u64,
    pub boot_id: [u8; 16],
    pub cursor: String,
}

impl Entry {
    pub fn get(&self, key: &str) -> Option<&[u8]> {
        self.fields.get(key).map(Vec::as_slice)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)
            .and_then(|value| std::str::from_utf8(value).ok())
    }

    pub fn raw_fields(&self) -> impl Iterator<Item = RawField<'_>> {
        self.payloads
            .iter()
            .filter_map(|payload| split_raw_payload(payload))
    }

    pub fn get_raw(&self, key: &[u8]) -> Option<&[u8]> {
        self.raw_fields()
            .find(|field| field.name == key)
            .map(|field| field.value)
    }

    pub fn get_raw_values(&self, key: &[u8]) -> Vec<&[u8]> {
        self.raw_fields()
            .filter_map(|field| (field.name == key).then_some(field.value))
            .collect()
    }
}

fn split_raw_payload(payload: &[u8]) -> Option<RawField<'_>> {
    let eq = payload.iter().position(|byte| *byte == b'=')?;
    Some(RawField {
        name: &payload[..eq],
        value: &payload[eq + 1..],
    })
}

/// Selects how boots are listed.
#[derive(Debug, Clone, Copy, Default)]
pub struct BootListOptions {
    /// Lists the boot IDs in ENTRY headers when the journal has no `_BOOT_ID`
    /// DATA at all, which the core writer can produce. `journalctl
    /// --list-boots` reports no boots for such a journal.
    pub header_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct BootInfo {
    pub index: i64,
    pub boot_id: String,
    pub first_entry: i64,
    pub last_entry: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct FileHeader {
    pub signature: [u8; 8],
    pub compatible_flags: u32,
    pub incompatible_flags: u32,
    pub state: u8,
    pub file_id: [u8; 16],
    pub machine_id: [u8; 16],
    pub header_size: u64,
    pub arena_size: u64,
    pub data_hash_table_size: u64,
    pub field_hash_table_size: u64,
    pub n_objects: u64,
    pub n_entries: u64,
    pub head_entry_realtime: u64,
    pub tail_entry_realtime: u64,
    pub tail_entry_monotonic: u64,
    pub head_entry_seqnum: u64,
    pub tail_entry_seqnum: u64,
    pub tail_entry_boot_id: [u8; 16],
    pub seqnum_id: [u8; 16],
    pub n_data: u64,
    pub n_fields: u64,
    pub n_tags: u64,
    pub n_entry_arrays: u64,
    pub data_hash_chain_depth: u64,
    pub field_hash_chain_depth: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FileHeaderSnapshot {
    pub(crate) header: FileHeader,
}

impl FileHeaderSnapshot {
    fn from_file(file: &JournalFile<Mmap>) -> Self {
        let header = file.journal_header_ref();
        Self {
            header: FileHeader {
                signature: header.signature,
                compatible_flags: header.compatible_flags,
                incompatible_flags: header.incompatible_flags,
                state: header.state,
                file_id: header.file_id,
                machine_id: header.machine_id,
                header_size: header.header_size,
                arena_size: header.arena_size,
                data_hash_table_size: header
                    .data_hash_table_size
                    .map(|value| value.get())
                    .unwrap_or(0),
                field_hash_table_size: header
                    .field_hash_table_size
                    .map(|value| value.get())
                    .unwrap_or(0),
                n_objects: header.n_objects,
                n_entries: header.n_entries,
                head_entry_realtime: header.head_entry_realtime,
                tail_entry_realtime: header.tail_entry_realtime,
                tail_entry_monotonic: header.tail_entry_monotonic,
                head_entry_seqnum: header.head_entry_seqnum,
                tail_entry_seqnum: header.tail_entry_seqnum,
                tail_entry_boot_id: header.tail_entry_boot_id,
                seqnum_id: header.seqnum_id,
                n_data: header.n_data,
                n_fields: header.n_fields,
                n_tags: header.n_tags,
                n_entry_arrays: header.n_entry_arrays,
                data_hash_chain_depth: header.data_hash_chain_depth,
                field_hash_chain_depth: header.field_hash_chain_depth,
            },
        }
    }
}

#[self_referencing]
struct ReaderCell {
    file: JournalFile<Mmap>,
    #[borrows(file)]
    #[not_covariant]
    reader: JournalReader<'this, Mmap>,
}

pub struct FileReader {
    inner: ReaderCell,
    temp_path: Option<PathBuf>,
    row: CurrentRowView,
    header_snapshot: FileHeaderSnapshot,
    bounds: ReaderBounds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRecoveryStatus {
    pub file_id: [u8; 16],
    pub status: RecoveryStatus,
}

fn key_from_metadata(metadata: CurrentRowMetadata) -> DirectoryEntryKey {
    DirectoryEntryKey {
        seqnum_id: metadata.seqnum_id,
        seqnum: metadata.seqnum,
        boot_id: metadata.boot_id,
        monotonic: metadata.monotonic,
        realtime: metadata.realtime,
        xor_hash: metadata.xor_hash,
    }
}

/// Entries that a scan could not read and passed over.
#[derive(Debug, Default)]
struct DamagedEntries {
    passed: u64,
    /// The scan ended before the end of a damaged list of entries.
    lost: bool,
    last_offset: Option<NonZeroU64>,
}

impl DamagedEntries {
    /// A filtered step looks for the next entry by its offset. If a damaged list of entries has a
    /// wrong offset, that search can go back to entries that were already read, without end.
    fn moves_on(&mut self, offset: NonZeroU64, direction: Direction, filtered: bool) -> bool {
        let goes_back = self.last_offset.is_some_and(|last| match direction {
            Direction::Forward => offset <= last,
            Direction::Backward => offset >= last,
        });
        self.last_offset = Some(offset);
        !(goes_back && filtered && self.passed != 0)
    }
}

fn scan_start(direction: Direction) -> Location {
    match direction {
        Direction::Forward => Location::Head,
        Direction::Backward => Location::Tail,
    }
}

enum StepStatus {
    Valid,
    Skip,
    End,
}

impl Drop for FileReader {
    fn drop(&mut self) {
        self.inner
            .with_file(|file| self.row.clear_current_best_effort(file));
        if let Some(path) = &self.temp_path {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl FileReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, ReaderOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, options: ReaderOptions) -> Result<Self> {
        Self::open_with_recovery(path, options, true)
    }

    pub(crate) fn open_with_recovery(
        path: impl AsRef<Path>,
        options: ReaderOptions,
        recovery: bool,
    ) -> Result<Self> {
        let path = path.as_ref();
        if is_zst_file(path) {
            return Self::open_zst(path, options, recovery);
        }

        let mut file = open_journal_file(path, options)?;
        file.set_reader_recovery(recovery);
        Self::recover_missing_header_tail(&file)?;
        let header_snapshot = FileHeaderSnapshot::from_file(&file);
        Ok(Self {
            inner: ReaderCellBuilder {
                file,
                reader_builder: |_file| JournalReader::default(),
            }
            .build(),
            temp_path: None,
            row: CurrentRowView::default(),
            header_snapshot,
            bounds: options.bounds,
        })
    }

    fn open_zst(path: &Path, options: ReaderOptions, recovery: bool) -> Result<Self> {
        let temp_path = decompress_zst_to_temp(path, "rust-sdk-journal")?;
        let mut file = match open_journal_file(&temp_path, options) {
            Ok(file) => file,
            Err(err) => {
                let _ = std::fs::remove_file(&temp_path);
                return Err(err);
            }
        };
        file.set_reader_recovery(recovery);
        if let Err(err) = Self::recover_missing_header_tail(&file) {
            drop(file);
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }
        let header_snapshot = FileHeaderSnapshot::from_file(&file);
        Ok(Self {
            inner: ReaderCellBuilder {
                file,
                reader_builder: |_file| JournalReader::default(),
            }
            .build(),
            temp_path: Some(temp_path),
            row: CurrentRowView::default(),
            header_snapshot,
            bounds: options.bounds,
        })
    }

    pub fn header(&self) -> FileHeader {
        if self.bounds == ReaderBounds::Snapshot {
            return self.header_snapshot.header;
        }
        self.live_header()
    }

    fn recover_missing_header_tail(file: &JournalFile<Mmap>) -> Result<()> {
        let header = file.journal_header_ref();
        let extent = file.reader_file_size()?;
        // Without the main array, a filtered read could still reach entries
        // through DATA postings; decide the visible prefix before any read.
        let missing_main_array = header.entry_array_offset.is_none() && header.n_entries != 0;
        if missing_main_array
            || header
                .tail_object_offset
                .is_some_and(|offset| offset.get().checked_add(16).is_none_or(|end| end > extent))
        {
            file.recover_reader_tail(&JournalError::ObjectExceedsFileBounds)?;
        }
        Ok(())
    }

    pub fn recovery_status(&self) -> RecoveryStatus {
        self.inner.with_file(JournalFile::recovery_status)
    }

    pub fn recovery_statuses(&self) -> Vec<FileRecoveryStatus> {
        let status = self.recovery_status();
        if status.incomplete() {
            vec![FileRecoveryStatus {
                file_id: self.header_snapshot.header.file_id,
                status,
            }]
        } else {
            Vec::new()
        }
    }

    pub(crate) fn cached_header(&self) -> FileHeaderSnapshot {
        self.header_snapshot
    }

    pub(crate) fn effective_header(&self) -> FileHeader {
        let mut header = self.header();
        self.inner.with_file(|file| {
            if let Some((seqnum, realtime, monotonic, boot)) = file.recovered_tail_metadata() {
                header.n_entries = file.reader_entry_count();
                header.tail_entry_seqnum = seqnum;
                header.tail_entry_realtime = realtime;
                header.tail_entry_monotonic = monotonic;
                header.tail_entry_boot_id = boot;
            }
        });
        header
    }

    pub(crate) fn take_recovery_change(&self) -> bool {
        self.inner
            .with_file(JournalFile::take_reader_recovery_change)
    }

    fn live_header(&self) -> FileHeader {
        self.inner
            .with_file(|file| FileHeaderSnapshot::from_file(file).header)
    }

    pub fn bucket_utilization(&self) -> Option<BucketUtilization> {
        self.inner.with_file(JournalFile::bucket_utilization)
    }

    #[doc(hidden)]
    pub fn mmap_stats(&self) -> Result<WindowManagerStats> {
        self.inner
            .with_file(|file| file.mmap_stats())
            .map_err(Into::into)
    }

    pub fn seek_head(&mut self) {
        self.inner
            .with_file(|file| self.row.clear_current_best_effort(file));
        self.inner.with_reader_mut(|reader| {
            reader.set_location(Location::Head);
        });
    }

    pub fn seek_tail(&mut self) {
        self.inner
            .with_file(|file| self.row.clear_current_best_effort(file));
        self.inner.with_reader_mut(|reader| {
            reader.set_location(Location::Tail);
        });
    }

    pub fn seek_realtime(&mut self, usec: u64) {
        self.inner
            .with_file(|file| self.row.clear_current_best_effort(file));
        self.inner.with_reader_mut(|reader| {
            reader.set_location(Location::Realtime(usec));
        });
    }

    /// Makes the entry at an offset that this file gave before the current one.
    pub(crate) fn move_to_entry(&mut self, offset: NonZeroU64) -> Result<()> {
        let row = &mut self.row;
        self.inner
            .with_mut(|fields| {
                fields.reader.release_object_guards();
                fields.reader.set_location(Location::ResolvedEntry(offset));
                row.load_entry(fields.file, offset)
            })
            .map_err(SdkError::from)?;
        Ok(())
    }

    /// Position inclusively using native cursor indexes in the requested direction.
    /// The existing `seek_cursor` method retains its original behavior.
    pub fn seek_cursor_direction(&mut self, cursor: &str, direction: Direction) -> Result<()> {
        let anchor = parse::directional_cursor_anchor(cursor)
            .map_err(|err| SdkError::InvalidCursor(err.to_string()))?;
        self.seek_cursor_anchor(&anchor, direction)
    }

    fn seek_cursor_anchor(
        &mut self,
        anchor: &journal_core::file::CursorAnchor,
        direction: Direction,
    ) -> Result<()> {
        self.inner.with_file(|file| self.row.clear_current(file))?;
        loop {
            let row = &mut self.row;
            let retry = self.inner.with_mut(|fields| {
                if !fields
                    .reader
                    .seek_cursor_direction(fields.file, anchor, direction)?
                {
                    return Ok(false);
                }
                let offset = fields.reader.get_entry_offset()?;
                match row.load_entry(fields.file, offset) {
                    Ok(_) => Ok(false),
                    Err(err)
                        if fields.reader.recover_after_error(
                            fields.file,
                            Location::Head,
                            &err,
                        )? =>
                    {
                        Ok(true)
                    }
                    Err(err) => Err(err),
                }
            })?;
            if !retry {
                return Ok(());
            }
        }
    }

    pub fn seek_cursor(&mut self, cursor: &str) -> Result<()> {
        let want = parse::parse_cursor_location(cursor, true)
            .map_err(|err| SdkError::InvalidCursor(err.to_string()))?;
        if want.realtime_set {
            self.seek_realtime(want.realtime);
        } else {
            self.seek_head();
        }
        while self.next()? {
            let current_cursor = self.get_cursor()?;
            let got = parse::parse_cursor_location(&current_cursor, false)
                .map_err(|err| SdkError::InvalidCursor(err.to_string()))?;
            if parse::cursor_location_at_or_after(&got, &want) {
                return Ok(());
            }
        }
        self.park_past_end()
    }

    /// Leaves a seek location after the last visible entry with no current
    /// entry: a cursor past the end is a seek location in libsystemd, not a
    /// tail, so later appends are still returned.
    pub(crate) fn park_past_end(&mut self) -> Result<()> {
        self.inner
            .with_file(|file| self.row.clear_current_best_effort(file));
        self.inner
            .with_mut(|fields| fields.reader.park_past_end(fields.file))?;
        Ok(())
    }

    pub fn next(&mut self) -> Result<bool> {
        self.step_valid(Direction::Forward, None)
    }

    pub fn previous(&mut self) -> Result<bool> {
        self.step_valid(Direction::Backward, None)
    }

    /// With `damage`, entries that cannot be read are passed over, as libsystemd does. Without it,
    /// they are an error, and the reader does not move.
    fn step_valid(
        &mut self,
        direction: Direction,
        mut damage: Option<&mut DamagedEntries>,
    ) -> Result<bool> {
        self.inner
            .with_file(|file| {
                if damage.is_none() {
                    file.pass_array_damage(false);
                }
                self.row.clear_current(file)
            })
            .map_err(SdkError::from)?;
        loop {
            let row = &mut self.row;
            let status = self.inner.with_mut(|fields| {
                let before_entry = fields.reader.get_entry_offset().ok();
                let before_anchor = if before_entry.is_none() {
                    fields.reader.location()
                } else {
                    Location::Head
                };
                let moved = fields.reader.step(fields.file, direction);
                if let Some(damage) = damage.as_deref_mut() {
                    let missing = fields.file.take_missing_array_items();
                    damage.passed = damage.passed.saturating_add(missing);
                }
                match moved {
                    Ok(true) => {}
                    Ok(false) => return Ok(StepStatus::End),
                    Err(err)
                        if damage.is_some()
                            && err.is_damaged_array()
                            && !fields.file.passes_array_damage() =>
                    {
                        // Only now: the error is what starts the recovery of a file with a
                        // lost tail, and that recovery did not help.
                        fields.file.pass_array_damage(true);
                        // The search by time uses the main list of entries. The lists of the
                        // selected values can be complete, so a scan of them reads more.
                        if matches!(before_anchor, Location::Realtime(_))
                            && fields.reader.has_filter()
                        {
                            fields.reader.set_location(scan_start(direction));
                        }
                        return Ok(StepStatus::Skip);
                    }
                    Err(err)
                        if damage.is_some()
                            && err.is_damaged_object()
                            && matches!(before_anchor, Location::Realtime(_)) =>
                    {
                        // The search by time met a damaged entry. A scan checks the time of every
                        // entry, so it can start from the end of the file.
                        fields.reader.set_location(scan_start(direction));
                        return Ok(StepStatus::Skip);
                    }
                    Err(err) => return Err(err),
                }

                let offset = fields.reader.get_entry_offset();
                if let (Some(damage), Ok(offset)) = (damage.as_deref_mut(), &offset) {
                    if !damage.moves_on(*offset, direction, fields.reader.has_filter()) {
                        damage.lost = true;
                        return Ok(StepStatus::End);
                    }
                }
                match offset.and_then(|offset| row.load_entry(fields.file, offset)) {
                    Ok(_) => Ok(StepStatus::Valid),
                    Err(err) if damage.is_some() && err.is_damaged_object() => {
                        if let Some(damage) = damage.as_deref_mut() {
                            damage.passed = damage.passed.saturating_add(1);
                        }
                        fields.reader.recover_or_pass_entry(
                            fields.file,
                            before_entry
                                .map(Location::ResolvedEntry)
                                .unwrap_or(before_anchor),
                            &err,
                        )?;
                        Ok(StepStatus::Skip)
                    }
                    Err(err)
                        if fields.reader.recover_after_error(
                            fields.file,
                            before_entry
                                .map(Location::ResolvedEntry)
                                .unwrap_or(before_anchor),
                            &err,
                        )? =>
                    {
                        Ok(StepStatus::Skip)
                    }
                    Err(err) => Err(err),
                }
            })?;

            match status {
                StepStatus::Valid => {
                    return Ok(true);
                }
                StepStatus::Skip => continue,
                StepStatus::End => {
                    self.inner
                        .with_file(|file| self.row.clear_current(file))
                        .map_err(SdkError::from)?;
                    return Ok(false);
                }
            }
        }
    }

    pub fn get_entry(&mut self) -> Result<Entry> {
        self.invalidate_entry_data_state();
        let inner = &mut self.inner;
        let row = &mut self.row;
        inner.with_mut(|fields| {
            if row.entry_offset().is_none() {
                let offset = fields.reader.get_entry_offset()?;
                row.load_entry(fields.file, offset)?;
            }
            read_current_row_entry(fields.file, row)
        })
    }

    pub fn visit_entry_payloads<F>(&mut self, mut visitor: F) -> Result<()>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        self.invalidate_entry_data_state();
        let inner = &mut self.inner;
        let row = &mut self.row;
        inner.with_mut(|fields| {
            fields.reader.release_object_guards();
            if row.entry_offset().is_none() {
                let offset = fields.reader.get_entry_offset()?;
                row.load_entry(fields.file, offset)?;
            }
            row.restart_data()?;
            loop {
                let payload = match row.read_next_payload(fields.file) {
                    Ok(Some(payload)) => payload,
                    Ok(None) => break,
                    Err(err) if recoverable_entry_data_error(&err) => continue,
                    Err(err) => {
                        let _ = row.reset_data_state(fields.file);
                        return Err(err.into());
                    }
                };
                let payload = row.payload_slice(payload);
                if let Err(err) = visitor(payload) {
                    let _ = row.reset_data_state(fields.file);
                    return Err(err);
                }
            }
            row.reset_data_state(fields.file)?;
            Ok(())
        })
    }

    pub fn clear_entry_data_state(&mut self) {
        self.inner
            .with_file(|file| self.row.reset_data_state_best_effort(file));
        self.inner
            .with_reader_mut(|reader| reader.entry_data_restart());
    }

    fn invalidate_entry_data_state(&mut self) {
        if self.row.data_state_active() {
            self.clear_entry_data_state();
        }
    }

    pub fn entry_data_restart(&mut self) -> Result<()> {
        self.inner
            .with_file(|file| self.row.clear_pins(file))
            .map_err(SdkError::from)?;
        self.inner
            .with_reader_mut(|reader| reader.entry_data_restart());
        if self.row.entry_offset().is_none() {
            let row = &mut self.row;
            self.inner.with_mut(|fields| {
                let offset = fields.reader.get_entry_offset()?;
                row.load_entry(fields.file, offset).map(|_| ())
            })?;
        }
        self.row.restart_data().map_err(Into::into)
    }

    pub fn enumerate_entry_payload(&mut self) -> Result<Option<&[u8]>> {
        let row = &mut self.row;
        let payload = self.inner.with_mut(|fields| {
            fields.reader.release_object_guards();
            loop {
                match row.read_next_payload(fields.file) {
                    Err(err) if recoverable_entry_data_error(&err) => continue,
                    other => break other,
                }
            }
        })?;
        Ok(payload.map(|payload| self.row.payload_slice(payload)))
    }

    pub fn collect_entry_payloads(&mut self, payloads: &mut Vec<Vec<u8>>) -> Result<()> {
        payloads.clear();
        self.visit_entry_payloads(|payload| {
            payloads.push(payload.to_vec());
            Ok(())
        })
    }

    pub fn get_entry_payload(&mut self, field: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut found = None;
        self.visit_entry_payloads(|payload| {
            if found.is_none()
                && payload.len() > field.len()
                && payload.starts_with(field)
                && payload[field.len()] == b'='
            {
                found = Some(payload.to_vec());
            }
            Ok(())
        })?;
        Ok(found)
    }

    pub fn get_realtime_usec(&self) -> Result<u64> {
        if let Some(metadata) = self.row.metadata() {
            return Ok(metadata.realtime);
        }
        self.inner
            .with(|fields| fields.reader.get_realtime_usec(fields.file))
            .map_err(Into::into)
    }

    pub fn get_seqnum(&self) -> Result<(u64, [u8; 16])> {
        let key = self.current_directory_entry_key()?;
        Ok((key.seqnum, key.seqnum_id))
    }

    pub fn get_monotonic_usec(&self) -> Result<(u64, [u8; 16])> {
        let key = self.current_directory_entry_key()?;
        Ok((key.monotonic, key.boot_id))
    }

    pub fn get_cursor(&self) -> Result<String> {
        if let Some(metadata) = self.row.metadata() {
            return Ok(format_cursor_from_key(key_from_metadata(metadata)));
        }
        let seqnum_id = self.header_snapshot.header.seqnum_id;
        self.inner
            .with(|fields| build_cursor(fields.file, fields.reader, seqnum_id))
    }

    fn current_directory_entry_key(&self) -> Result<DirectoryEntryKey> {
        if let Some(metadata) = self.row.metadata() {
            return Ok(key_from_metadata(metadata));
        }
        self.inner.with(|fields| {
            let offset = fields.reader.get_entry_offset()?;
            let entry = fields.file.entry_ref(offset)?;
            Ok(DirectoryEntryKey {
                seqnum_id: self.header_snapshot.header.seqnum_id,
                seqnum: entry.header.seqnum,
                boot_id: entry.header.boot_id,
                monotonic: entry.header.monotonic,
                realtime: entry.header.realtime,
                xor_hash: entry.header.xor_hash,
            })
        })
    }

    pub fn test_cursor(&self, cursor: &str) -> Result<bool> {
        let current = match self.get_cursor() {
            Ok(cursor) => cursor,
            Err(SdkError::Journal(JournalError::UnsetCursor)) => return Err(SdkError::NoEntry),
            Err(err) => return Err(err),
        };
        let current = parse::parse_cursor_location(&current, false)
            .map_err(|err| SdkError::InvalidCursor(err.to_string()))?;
        let Ok(want) = parse::parse_cursor_location(cursor, false) else {
            return Ok(false);
        };
        Ok(parse::cursor_location_matches(&current, &want))
    }

    pub fn add_match(&mut self, data: &[u8]) {
        self.inner.with_reader_mut(|reader| reader.add_match(data));
    }

    pub fn add_conjunction(&mut self) -> Result<()> {
        self.inner
            .with_mut(|fields| fields.reader.add_conjunction(fields.file))
            .map_err(Into::into)
    }

    pub fn add_disjunction(&mut self) -> Result<()> {
        self.inner
            .with_mut(|fields| fields.reader.add_disjunction(fields.file))
            .map_err(Into::into)
    }

    pub fn flush_matches(&mut self) {
        self.inner
            .with_file(|file| self.row.clear_current_best_effort(file));
        self.inner.with_reader_mut(|reader| reader.flush_matches());
    }
}

impl FileReader {
    fn header_realtime_start(&self) -> u64 {
        self.header_snapshot.header.head_entry_realtime
    }

    pub fn enumerate_fields(&mut self) -> Result<Vec<String>> {
        self.invalidate_entry_data_state();
        match self.enumerate_fields_indexed() {
            Ok(fields) => Ok(fields),
            Err(err @ SdkError::Journal(JournalError::CyclicObjectChain)) => Err(err),
            Err(_) => enumerate_file_fields_by_scan(self),
        }
    }

    pub(crate) fn enumerate_fields_indexed(&mut self) -> Result<Vec<String>> {
        self.invalidate_entry_data_state();
        self.inner.with_file(enumerate_file_fields_indexed)
    }

    pub fn query_unique(&mut self, field_name: &str) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        self.visit_unique_values(field_name, |value| {
            out.push(value.to_vec());
            Ok(())
        })?;
        Ok(out)
    }

    pub fn visit_unique_values<F>(&mut self, field_name: &str, visitor: F) -> Result<()>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        self.invalidate_entry_data_state();
        let decompressed = self.row.decompressed_mut();
        self.inner.with_file(|file| {
            visit_file_unique_values_indexed(file, field_name.as_bytes(), decompressed, visitor)
        })
    }

    pub fn query_unique_state(&mut self, field_name: &str) -> Result<()> {
        self.invalidate_entry_data_state();
        self.inner.with_mut(|fields| {
            fields
                .reader
                .field_data_query_unique(fields.file, field_name.as_bytes())
        })?;
        Ok(())
    }

    pub fn restart_unique_state(&mut self) {
        self.inner
            .with_reader_mut(|reader| reader.field_data_restart());
    }

    pub fn clear_unique_state(&mut self) {
        self.inner
            .with_reader_mut(|reader| reader.field_data_clear());
    }

    pub fn enumerate_unique_payload(&mut self, field_name: &str) -> Result<Option<Vec<u8>>> {
        let field = field_name.as_bytes();
        let decompressed = self.row.decompressed_mut();
        self.inner.with_mut(|fields| {
            let Some(data) = fields.reader.field_data_enumerate(fields.file)? else {
                return Ok(None);
            };
            let payload = if data.is_compressed() {
                decompressed.clear();
                let len = data.decompress(decompressed)?;
                &decompressed[..len]
            } else {
                data.raw_payload()
            };
            let Some(_) = payload
                .strip_prefix(field)
                .and_then(|rest| rest.strip_prefix(b"="))
            else {
                return Err(SdkError::VerificationError(
                    "field DATA chain object does not match requested field".to_string(),
                ));
            };
            Ok(Some(payload.to_vec()))
        })
    }
}

#[cfg(test)]
mod tests;
