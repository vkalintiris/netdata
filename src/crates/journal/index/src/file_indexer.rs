//! Journal file indexing functionality.
//!
//! This module provides the [`FileIndexer`] type which creates searchable
//! indexes from journal files. The indexing process extracts:
//!
//! - Time-based histograms for efficient range queries
//! - Bitmap indexes for fast field=value lookups
//! - Metadata about available and indexed fields

use crate::{
    Bitmap, FieldName, FieldValuePair, FileIndex, Histogram, IndexError, Microseconds, Result,
    Seconds,
};
use journal_core::collections::{HashMap, HashSet};
use journal_core::error::JournalError;
use journal_core::file::{HashableObject, JournalFile, Mmap, offset_array::InlinedCursor};
use journal_registry::{File, FileIdentity};
use std::collections::hash_map::Entry;
use std::num::NonZeroU64;
use tracing::{trace, warn};

/// Default maximum number of unique values to index per field.
pub const DEFAULT_MAX_UNIQUE_VALUES_PER_FIELD: usize = 500;

/// Default maximum payload size (in bytes) for field values to index.
pub const DEFAULT_MAX_FIELD_PAYLOAD_SIZE: usize = 100;

/// Configuration limits for the indexing process.
///
/// These limits protect against unbounded memory growth when indexing
/// journal files with high-cardinality fields or large payloads.
#[derive(Debug, Clone, Copy)]
pub struct IndexingLimits {
    /// Maximum number of unique values to index per field.
    ///
    /// Fields with more unique values than this limit will have their indexing
    /// truncated. This protects against high-cardinality fields (e.g., MESSAGE
    /// with millions of unique values) causing memory exhaustion.
    pub max_unique_values_per_field: usize,

    /// Maximum payload size (in bytes) for field values to index.
    ///
    /// Field values with payloads larger than this limit (or compressed values)
    /// will be skipped. This prevents large binary data or encoded content
    /// from consuming excessive memory.
    pub max_field_payload_size: usize,
}

impl Default for IndexingLimits {
    fn default() -> Self {
        Self {
            max_unique_values_per_field: DEFAULT_MAX_UNIQUE_VALUES_PER_FIELD,
            max_field_payload_size: DEFAULT_MAX_FIELD_PAYLOAD_SIZE,
        }
    }
}

/// Reusable indexer for creating searchable indexes from journal files.
///
/// # Indexing Process
///
/// The indexer performs three main tasks:
///
/// 1. **Histogram Construction**: Creates time-based buckets for efficient
///    range queries. Entries are ordered by their source timestamp (if
///    available) or realtime timestamp.
///
/// 2. **Bitmap Index Creation**: For each specified field, creates bitmap
///    indexes mapping field=value pairs to entry indices, enabling fast
///    filtered queries.
///
/// 3. **Metadata Collection**: Tracks which fields are available in the file
///    and which were indexed.
///
/// # Concurrent Write Handling
///
/// The indexer captures the journal file's `tail_object_offset` at the start of indexing
/// to create a consistent snapshot. Any entries written to the file after indexing begins
/// are ignored, preventing race conditions with concurrent writers.
#[derive(Debug)]
pub struct FileIndexer {
    /// Configuration limits for the indexing process.
    limits: IndexingLimits,

    // Associates a source timestamp DATA object offset with its value and
    // inlined cursor
    source_timestamp_cursor_pairs: Vec<(NonZeroU64, Microseconds, InlinedCursor)>,

    // Scratch buffer to collect entry offsets from the inlined cursor of a
    // source timestamp value, or the global entry offset array
    entry_offsets: Vec<NonZeroU64>,

    // Associates a source timestamp value with its entry offset
    source_timestamp_entry_offset_pairs: Vec<(Microseconds, NonZeroU64)>,

    // Associates a journal file's entry realtime value with its offset
    realtime_entry_offset_pairs: Vec<(Microseconds, NonZeroU64)>,

    // Scratch buffer to collect the indices of entries in which a data
    // object appears
    entry_indices: Vec<u32>,

    // Maps entry offsets to an index of an implicitly defined time-ordered
    // array of entries
    entry_offset_index: HashMap<NonZeroU64, u64>,
}

/// Whether `candidate` comes before `current` in the item list of the entry at
/// `entry_offset`. An unreadable entry keeps `current`; postings that name no
/// entry are dropped later by the global entry array membership check.
fn precedes_in_entry(
    journal_file: &JournalFile<Mmap>,
    entry_offset: NonZeroU64,
    candidate: NonZeroU64,
    current: NonZeroU64,
) -> bool {
    let Ok(entry) = journal_file.entry_ref(entry_offset) else {
        return false;
    };
    for index in 0..entry.items.len() {
        let item = entry.items.get(index);
        if item == candidate.get() {
            return true;
        }
        if item == current.get() {
            return false;
        }
    }
    false
}

impl Default for FileIndexer {
    fn default() -> Self {
        Self::new(IndexingLimits::default())
    }
}

impl FileIndexer {
    /// Create a new indexer with the specified configuration limits.
    pub fn new(limits: IndexingLimits) -> Self {
        Self {
            limits,
            source_timestamp_cursor_pairs: Vec::new(),
            entry_offsets: Vec::new(),
            source_timestamp_entry_offset_pairs: Vec::new(),
            realtime_entry_offset_pairs: Vec::new(),
            entry_indices: Vec::new(),
            entry_offset_index: HashMap::default(),
        }
    }
}

impl FileIndexer {
    /// Create a searchable index from a journal file.
    ///
    /// # Arguments
    /// * `file` - The journal file to index
    /// * `source_timestamp_field` - Optional field to use for timestamps
    /// * `field_names` - Fields to create bitmap indexes for
    /// * `bucket_duration` - Duration of histogram buckets
    pub fn index(
        &mut self,
        file: &File,
        source_timestamp_field: Option<&FieldName>,
        field_names: &[FieldName],
        bucket_duration: Seconds,
    ) -> Result<FileIndex> {
        self.source_timestamp_cursor_pairs = Vec::new();
        self.source_timestamp_entry_offset_pairs = Vec::new();
        self.realtime_entry_offset_pairs = Vec::new();
        self.entry_indices = Vec::new();
        self.entry_offsets = Vec::new();
        self.entry_offset_index = HashMap::default();

        let window_size = 32 * 1024 * 1024;
        // Taken before and after opening: if the file was replaced in between,
        // the opened file may be either one, so the index would carry the
        // wrong identity until the registry processes the replacement.
        let source = FileIdentity::of(file.as_path());
        let journal_file = JournalFile::<Mmap>::open(file, window_size)?;
        if FileIdentity::differs(source.as_ref(), FileIdentity::of(file.as_path()).as_ref()) {
            return Err(IndexError::FileReplaced);
        }

        // NOTE: Capture the maximum valid entry offset at the start of
        // indexing.
        //
        // This prevents race conditions when the journal file is being
        // actively written to. The `tail_object_offset` from the header tells
        // us the offset of the last object in the file at this moment. Any
        // entry offset beyond this was added after we started indexing and
        // should be ignored.
        let Some(tail_object_offset) = journal_file.journal_header_ref().tail_object_offset else {
            return Err(IndexError::MissingOffset);
        };

        // Capture indexing timestamp
        let indexed_at = Seconds::now();

        // Capture whether the file was online when indexed.
        //
        // A file is considered online if:
        // 1. The journal header state is 1 (STATE_ONLINE), OR
        // 2. The file is an "Active" file by filename (e.g., system.journal
        //    without the @seqnum_id-head_seqnum-head_realtime suffix)
        //
        // We check both conditions because systemd-journal may temporarily set
        // `state != 1` on active journal files (e.g., during flush operations).
        // If we only checked the header state, we might incorrectly mark an
        // active file as offline/archived, causing its cache entry to be
        // considered "always fresh" and never re-indexed. This would result
        // in the file being excluded from queries for current time ranges
        // because its bounded time range (from when it was indexed) doesn't
        // overlap with the query range.
        //
        let was_online = journal_file.journal_header_ref().state == 1 || file.is_active();

        // Build the file histogram
        let histogram = self.build_histogram(
            &journal_file,
            source_timestamp_field,
            bucket_duration,
            tail_object_offset,
        )?;

        // Use the (timestamp, entry-offset) pairs to construct a vector that
        // will contain entry offsets sorted by time
        let entry_offsets = self
            .source_timestamp_entry_offset_pairs
            .iter()
            .map(|(_, entry_offset)| entry_offset.get() as u32)
            .collect();

        // Create the bitmaps for field=value pairs
        let entries =
            self.build_entries_index(&journal_file, field_names, tail_object_offset, was_online)?;

        // Convert field_names to HashSet<FieldName> for indexed_fields
        let indexed_fields: HashSet<FieldName> = field_names.iter().cloned().collect();

        let mut file_fields = HashSet::default();
        for field in journal_file.fields() {
            let field = field?;
            let field_name = String::from_utf8_lossy(field.raw_payload()).into_owned();
            file_fields.insert(FieldName::new_unchecked(field_name));
        }

        Ok(FileIndex::new(
            file.clone(),
            source,
            indexed_at,
            was_online,
            histogram,
            entry_offsets,
            file_fields,
            indexed_fields,
            entries,
        ))
    }

    /// Build bitmap indexes for field=value pairs.
    ///
    /// For each field in `field_names`, this iterates through all data objects
    /// for that field and creates a bitmap mapping each unique field=value pair
    /// to the entry indices where it appears.
    ///
    /// Only entries with offsets <= `tail_object_offset` are included in the
    /// bitmaps, ensuring a consistent snapshot.
    ///
    /// Fields with more than `self.limits.max_unique_values_per_field` unique values
    /// will have their indexing truncated to prevent unbounded memory growth.
    fn build_entries_index(
        &mut self,
        journal_file: &JournalFile<Mmap>,
        field_names: &[FieldName],
        tail_object_offset: NonZeroU64,
        was_online: bool,
    ) -> Result<HashMap<FieldValuePair, Bitmap>> {
        let mut entries_index = HashMap::default();
        let mut issues = FieldIndexIssues::default();

        for field_name in field_names {
            self.index_field_values(
                journal_file,
                field_name,
                tail_object_offset,
                &mut entries_index,
                &mut issues,
            )?;
        }

        issues.log(journal_file, self.limits, was_online);
        Ok(entries_index)
    }

    fn index_field_values<'a>(
        &mut self,
        journal_file: &JournalFile<Mmap>,
        field_name: &'a FieldName,
        tail_object_offset: NonZeroU64,
        entries_index: &mut HashMap<FieldValuePair, Bitmap>,
        issues: &mut FieldIndexIssues<'a>,
    ) -> Result<()> {
        let field_data_iterator = match journal_file.field_data_objects(field_name.as_bytes()) {
            Ok(field_data_iterator) => field_data_iterator,
            Err(JournalError::CyclicObjectChain) => {
                return Err(JournalError::CyclicObjectChain.into());
            }
            Err(e) => {
                warn!(
                    "failed to iterate field data objects for field '{}' in file {}: {:#?}",
                    field_name,
                    journal_file.file().path(),
                    e
                );
                return Ok(());
            }
        };
        let mut state = FieldIndexState::default();
        for data_object in field_data_iterator {
            if state.unique_values_count >= self.limits.max_unique_values_per_field {
                state.was_truncated = true;
                break;
            }

            let (data_payload, inlined_cursor) = {
                let data_object = match data_object {
                    Ok(data_object) => data_object,
                    Err(JournalError::CyclicObjectChain) => {
                        return Err(JournalError::CyclicObjectChain.into());
                    }
                    Err(_) => continue,
                };
                if data_object.raw_payload().len() >= self.limits.max_field_payload_size
                    || data_object.is_compressed()
                {
                    state.ignored_large_payloads += 1;
                    continue;
                }

                let data_payload = String::from_utf8_lossy(data_object.raw_payload()).into_owned();
                let Some(inlined_cursor) =
                    journal_file.reader_inlined_cursor(&data_object.header)?
                else {
                    continue;
                };
                (data_payload, inlined_cursor)
            };

            let Some(pair) = FieldValuePair::parse(&data_payload) else {
                warn!("Invalid field=value format: {}", data_payload);
                continue;
            };
            if self.collect_data_entry_indices(journal_file, inlined_cursor, tail_object_offset)? {
                insert_field_bitmap(entries_index, field_name, pair.value(), &self.entry_indices);
                state.unique_values_count += 1;
            }
        }

        issues.record(field_name, state);
        Ok(())
    }

    fn collect_data_entry_indices(
        &mut self,
        journal_file: &JournalFile<Mmap>,
        inlined_cursor: InlinedCursor,
        tail_object_offset: NonZeroU64,
    ) -> Result<bool> {
        self.entry_offsets.clear();
        inlined_cursor.collect_offsets(journal_file, &mut self.entry_offsets)?;

        self.entry_indices.clear();
        for entry_offset in self
            .entry_offsets
            .iter()
            .copied()
            .filter(|offset| *offset <= tail_object_offset)
        {
            // A posting outside the global array is not an entry of this
            // snapshot: a live writer links DATA before it counts the entry,
            // and older versions of this writer could close a file with the
            // links of a failed append.
            let Some(entry_index) = self.entry_offset_index.get(&entry_offset) else {
                continue;
            };
            self.entry_indices.push(*entry_index as u32);
        }

        if self.entry_indices.is_empty() {
            return Ok(false);
        }
        self.entry_indices.sort_unstable();
        Ok(true)
    }

    /// Collect timestamp information from a source timestamp field.
    ///
    /// This extracts (timestamp, entry_offset) pairs from the specified source
    /// field (typically `_SOURCE_REALTIME_TIMESTAMP`). The pairs are sorted by
    /// timestamp and used to build `entry_offset_index`, which maps each entry
    /// offset to its position in the time-ordered sequence.
    ///
    /// If the source field is missing for some entries, those entries will be
    /// handled later using the journal file's realtime timestamp.
    fn collect_source_field_info(
        &mut self,
        journal_file: &JournalFile<Mmap>,
        source_field_name: &[u8],
        tail_object_offset: NonZeroU64,
    ) -> Result<()> {
        // Create an iterator over all the different values the field can take
        let field_data_iterator =
            journal_file.field_data_objects_with_offsets(source_field_name)?;

        // Collect all the inlined cursors of the source timestamp field
        self.source_timestamp_cursor_pairs.clear();
        let mut decompressed = Vec::new();
        for data_object_result in field_data_iterator {
            let (data_offset, data_object) = match data_object_result {
                Ok(item) => item,
                Err(JournalError::CyclicObjectChain) => {
                    return Err(JournalError::CyclicObjectChain.into());
                }
                Err(_) => {
                    warn!("loading data object failed");
                    continue;
                }
            };

            // The query scanner reads decompressed payloads, so a compressed
            // value is decompressed here too.
            let parsed = if data_object.is_compressed() {
                match data_object.decompress(&mut decompressed) {
                    Ok(len) => crate::field_types::parse_timestamp_payload(
                        source_field_name,
                        &decompressed[..len],
                    ),
                    Err(_) => {
                        warn!("decompressing source timestamp failed");
                        continue;
                    }
                }
            } else {
                crate::field_types::parse_timestamp(source_field_name, &data_object)
            };
            let Ok(source_timestamp) = parsed else {
                warn!("parsing source timestamp failed");
                continue;
            };

            let Some(ic) = journal_file.reader_inlined_cursor(&data_object.header)? else {
                use journal_core::file::JournalState;

                let file_state = JournalState::try_from(journal_file.journal_header_ref().state)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|_| "UNKNOWN".to_string());

                warn!(
                    "orphaned data object (no entries) for _SOURCE_REALTIME_TIMESTAMP={} in {} (state: {})",
                    source_timestamp,
                    journal_file.file().path(),
                    file_state
                );
                continue;
            };

            self.source_timestamp_cursor_pairs.push((
                data_offset,
                Microseconds(source_timestamp),
                ic,
            ));
        }

        // Collect all the [source_timestamp, entry-offset] pairs. An entry
        // carrying the source field more than once keeps the value the query
        // scanner (`get_timestamp_field`) reads: the first one in the entry's
        // item order. Writers usually sort items by DATA offset, but journald's
        // flush (`journal_file_copy_entry`) keeps the source entry's order, so
        // the order is read from the entry itself. Only repeated fields pay it.
        self.source_timestamp_entry_offset_pairs.clear();
        self.entry_offset_index.clear();
        let mut pair_data_offsets: Vec<NonZeroU64> = Vec::new();
        for (data_offset, ts, ic) in self.source_timestamp_cursor_pairs.iter() {
            self.entry_offsets.clear();

            ic.collect_offsets(journal_file, &mut self.entry_offsets)?;

            // Postings past the captured tail belong to entries published
            // after this snapshot, like the global array filter below.
            for entry_offset in &self.entry_offsets {
                if *entry_offset > tail_object_offset {
                    continue;
                }
                match self.entry_offset_index.entry(*entry_offset) {
                    Entry::Vacant(slot) => {
                        slot.insert(self.source_timestamp_entry_offset_pairs.len() as u64);
                        self.source_timestamp_entry_offset_pairs
                            .push((*ts, *entry_offset));
                        pair_data_offsets.push(*data_offset);
                    }
                    Entry::Occupied(slot) => {
                        let index = *slot.get() as usize;
                        if precedes_in_entry(
                            journal_file,
                            *entry_offset,
                            *data_offset,
                            pair_data_offsets[index],
                        ) {
                            self.source_timestamp_entry_offset_pairs[index].0 = *ts;
                            pair_data_offsets[index] = *data_offset;
                        }
                    }
                }
            }
        }
        // Sort the [source_timestamp, entry-offset] pairs
        self.source_timestamp_entry_offset_pairs.sort_unstable();
        self.rebuild_entry_offset_index();

        Ok(())
    }

    /// Maps each entry offset to its position in the time-sorted pairs and
    /// keeps the first pair of any entry seen twice, so the histogram counts
    /// every entry once.
    fn rebuild_entry_offset_index(&mut self) {
        self.entry_offset_index.clear();
        let pairs = &mut self.source_timestamp_entry_offset_pairs;
        let mut kept = 0;
        for idx in 0..pairs.len() {
            let pair = pairs[idx];
            if let Some(previous) = self.entry_offset_index.insert(pair.1, kept as _) {
                self.entry_offset_index.insert(pair.1, previous);
                continue;
            }
            pairs[kept] = pair;
            kept += 1;
        }
        pairs.truncate(kept);
    }

    /// Build a time-based histogram for the journal file.
    ///
    /// This creates a histogram that maps time ranges to entry counts, enabling
    /// efficient time-range queries. The histogram uses the source timestamp field
    /// if available, falling back to the journal file's realtime timestamp for
    /// entries where the source field is missing.
    ///
    /// The method:
    /// 1. Collects timestamps from the source field (if specified)
    /// 2. Loads the global entry offset array
    /// 3. Fills in missing timestamps using realtime values
    /// 4. Sorts all (timestamp, entry_offset) pairs by time
    /// 5. Constructs the histogram with the specified bucket duration
    fn build_histogram(
        &mut self,
        journal_file: &JournalFile<Mmap>,
        source_timestamp_field_name: Option<&FieldName>,
        bucket_duration: Seconds,
        tail_object_offset: NonZeroU64,
    ) -> Result<Histogram> {
        // Collect information from the source timestamp field
        if let Some(source_field_name) = source_timestamp_field_name {
            self.collect_source_field_info(
                journal_file,
                source_field_name.as_bytes(),
                tail_object_offset,
            )?;
        }

        // At this point:
        //
        // - `self.source_timestamp_entry_offset_pairs`: contains a vector of
        //   (timestamp, entry-offset) pairs sorted by time,
        // - `self.entry_offset_index`: maps an entry offset to a number
        //   with the following invariant:
        //      if (e1.offset < e2.offset) then e1.number < e2.number.

        // Load the global entry offset array from the file
        self.entry_offsets.clear();
        journal_file.entry_offsets(&mut self.entry_offsets)?;

        // Iterate through entry offsets and find entries for which we could
        // not collect a timestamp. In this case, fall-back to using the journal
        // file's realtime timestamp. Filter out offsets beyond our maximum.
        self.realtime_entry_offset_pairs.clear();
        let mut source_members = 0;
        for entry_offset in self
            .entry_offsets
            .iter()
            .copied()
            .filter(|offset| *offset <= tail_object_offset)
        {
            if self.entry_offset_index.contains_key(&entry_offset) {
                // We have the timestamp of this entry offset
                source_members += 1;
                continue;
            }

            // We don't know the timestamp of this entry offset, use
            // the journal's file realtime timestamp.

            let timestamp = {
                let entry = journal_file.entry_ref(entry_offset)?;
                entry.header.realtime
            };

            // Add the new (timestamp, entry-offset) pair
            self.realtime_entry_offset_pairs
                .push((Microseconds(timestamp), entry_offset));
        }

        // At this point:
        //
        // - `self.realtime_entry_offset_pairs`: contains (timestamp, entry-offset)
        // pairs of all the entries for which we had to use the journal file's
        // realtime timestamp.

        // Source postings outside the global array are dropped for the same
        // reasons as in `collect_data_entry_indices`.
        let pruned = source_members < self.entry_offset_index.len();
        if pruned {
            let members: HashSet<NonZeroU64> = self
                .entry_offsets
                .iter()
                .copied()
                .filter(|offset| *offset <= tail_object_offset)
                .collect();
            self.source_timestamp_entry_offset_pairs
                .retain(|(_, offset)| members.contains(offset));
        }

        // Reconstruct our indexes if we have entries whose time does not
        // come from the source timestamp
        if pruned || !self.realtime_entry_offset_pairs.is_empty() {
            // Extend the vector holding pairs collected from the source timestamp
            // with the pairs collected from the realtime timestamp and
            // sort it by time again.
            self.source_timestamp_entry_offset_pairs
                .append(&mut self.realtime_entry_offset_pairs);
            self.source_timestamp_entry_offset_pairs.sort_unstable();

            // We need to rebuild the `self.entry_offset_index` because
            // we found entry offsets from the global entry offset array
            // whose timestamp is assume to be equal to the realtime timestamp
            // of the journal file
            self.rebuild_entry_offset_index();
        }

        // At this point, we have information about the order and the time
        // of all entries in the journal file:
        //
        // - `self.source_timestamp_entry_offset_pairs`: contains a vector of
        //   (timestamp, entry-offset) pairs sorted by time,
        // - `self.entry_offset_index`: maps an entry offset to a number
        //   with the following invariant:
        //      if (e1.offset < e2.offset) then e1.number < e2.number.
        //
        // We can proceed with building the histogram

        // Now we can build the file histogram
        Histogram::from_timestamp_offset_pairs(
            bucket_duration,
            self.source_timestamp_entry_offset_pairs.as_slice(),
        )
    }
}

#[derive(Default)]
struct FieldIndexState {
    unique_values_count: usize,
    ignored_large_payloads: usize,
    was_truncated: bool,
}

#[derive(Default)]
struct FieldIndexIssues<'a> {
    truncated_fields: Vec<&'a FieldName>,
    fields_with_large_payloads: Vec<&'a FieldName>,
}

impl<'a> FieldIndexIssues<'a> {
    fn record(&mut self, field_name: &'a FieldName, state: FieldIndexState) {
        if state.was_truncated {
            self.truncated_fields.push(field_name);
        }
        if state.ignored_large_payloads > 0 {
            self.fields_with_large_payloads.push(field_name);
        }
    }

    fn log(&self, journal_file: &JournalFile<Mmap>, limits: IndexingLimits, was_online: bool) {
        self.log_truncated_fields(journal_file, limits, was_online);
        self.log_large_payload_fields(journal_file, was_online);
    }

    fn log_truncated_fields(
        &self,
        journal_file: &JournalFile<Mmap>,
        limits: IndexingLimits,
        was_online: bool,
    ) {
        if self.truncated_fields.is_empty() {
            return;
        }

        let field_names: Vec<&str> = self.truncated_fields.iter().map(|f| f.as_str()).collect();
        let msg = format!(
            "File '{}': {} field(s) truncated due to cardinality limit ({}): {:?}",
            journal_file.file().path(),
            self.truncated_fields.len(),
            limits.max_unique_values_per_field,
            field_names
        );
        if was_online {
            trace!("{msg}");
        } else {
            warn!("{msg}");
        }
    }

    fn log_large_payload_fields(&self, journal_file: &JournalFile<Mmap>, was_online: bool) {
        if self.fields_with_large_payloads.is_empty() {
            return;
        }

        let field_names: Vec<&str> = self
            .fields_with_large_payloads
            .iter()
            .map(|f| f.as_str())
            .collect();
        let msg = format!(
            "File '{}': {} field(s) had values skipped due to large payloads: {:?}",
            journal_file.file().path(),
            self.fields_with_large_payloads.len(),
            field_names
        );
        if was_online {
            trace!("{msg}");
        } else {
            tracing::info!("{msg}");
        }
    }
}

fn insert_field_bitmap(
    entries_index: &mut HashMap<FieldValuePair, Bitmap>,
    field_name: &FieldName,
    value: &str,
    entry_indices: &[u32],
) {
    let mut bitmap =
        Bitmap::from_sorted_iter(entry_indices.iter().copied()).expect("sorted entry indices");
    bitmap.optimize();

    let field_name = FieldName::new_unchecked(field_name);
    let key = FieldValuePair::new_unchecked(field_name, value.to_string());
    entries_index.insert(key, bitmap);
}
