use super::*;
use crate::boots::{BootRange, order_boots};
use std::collections::{HashMap, HashSet, VecDeque};

const DIRECTORY_UNIQUE_CACHE_CAPACITY: usize = 8;

pub struct DirectoryReader {
    files: Vec<FileReader>,
    index: usize,
    pending_realtime_seek: Option<u64>,
    realtime_seek_bound: Option<(u64, Direction)>,
    candidates: Vec<Option<DirectoryCandidate>>,
    current_key: Option<DirectoryEntryKey>,
    /// File index and entry offset of `current_key`, so a failed move can park
    /// on it and keep it current as libsystemd does.
    key_position: Option<(usize, NonZeroU64)>,
    boundary: DirectoryBoundary,
    direction: Option<Direction>,
    /// Set by a forward cursor seek that found no entry: reversing continues
    /// from each file's own seek location instead of the tail, so entries
    /// appended after the seek are not returned by previous.
    past_end: bool,
    boot_newest: HashMap<[u8; 16], DirectoryBootNewest>,
    unique_cache: HashMap<DirectoryUniqueCacheKey, DirectoryUniqueCacheEntry>,
    unique_cache_order: VecDeque<DirectoryUniqueCacheKey>,
    unique_state: Option<DirectoryUniqueState>,
    #[cfg(test)]
    unique_cache_builds: usize,
    pub(super) non_overlapping: bool,
    recovery_changed: bool,
    merging: bool,
}

/// A head or tail location that has no entry key yet. libsystemd keeps such a
/// location across failed moves: previous at the head and next at the tail
/// return nothing, even after live appends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectoryBoundary {
    Head,
    Tail,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DirectoryUniqueCacheKey {
    field_name: String,
    files: Vec<DirectoryUniqueFileSignature>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DirectoryUniqueFileSignature {
    recovery_reason: RecoveryReason,
    file_id: [u8; 16],
    n_objects: u64,
    n_entries: u64,
    n_data: u64,
    n_fields: u64,
    head_entry_seqnum: u64,
    tail_entry_seqnum: u64,
    head_entry_realtime: u64,
    tail_entry_realtime: u64,
    tail_entry_monotonic: u64,
    tail_entry_boot_id: [u8; 16],
}

#[derive(Debug, Clone)]
struct DirectoryUniqueCacheEntry {
    payloads: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct DirectoryUniqueState {
    key: DirectoryUniqueCacheKey,
    index: usize,
}

#[derive(Debug, Clone, Copy)]
struct DirectoryCandidate {
    reader_index: usize,
    key: DirectoryEntryKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DirectoryEntryKey {
    pub(super) seqnum_id: [u8; 16],
    pub(super) seqnum: u64,
    pub(super) boot_id: [u8; 16],
    pub(super) monotonic: u64,
    pub(super) realtime: u64,
    pub(super) xor_hash: u64,
}

#[derive(Debug, Clone, Copy)]
struct DirectoryBootNewest {
    machine_id: [u8; 16],
    monotonic: u64,
    realtime: u64,
}

impl DirectoryReader {
    pub fn recovery_statuses(&self) -> Vec<FileRecoveryStatus> {
        self.files
            .iter()
            .filter_map(|file| {
                let status = file.recovery_status();
                status.incomplete().then_some(FileRecoveryStatus {
                    file_id: file.header_snapshot.header.file_id,
                    status,
                })
            })
            .collect()
    }
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_options(path, ReaderOptions::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, options: ReaderOptions) -> Result<Self> {
        let path = path.as_ref();
        if !path.is_dir() {
            return Err(SdkError::InvalidPath(format!(
                "not a directory: {}",
                path.display()
            )));
        }

        let mut files = Vec::new();
        for file_path in collect_journal_files(path)? {
            if let Ok(reader) = FileReader::open_with_options(&file_path, options) {
                files.push(reader);
            }
        }

        Self::from_readers(files, true)
    }

    pub fn open_files<I, P>(paths: I) -> Result<Self>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        Self::open_files_with_options(paths, ReaderOptions::default())
    }

    pub fn open_files_with_options<I, P>(paths: I, options: ReaderOptions) -> Result<Self>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let paths: Vec<PathBuf> = paths
            .into_iter()
            .map(|p| p.as_ref().to_path_buf())
            .collect();
        let mut files = Vec::new();
        for path in unique_files(&paths) {
            if !path.is_file() || !is_journal_file_name(&path) {
                return Err(SdkError::InvalidPath(format!(
                    "not a journal file: {}",
                    path.display()
                )));
            }
            files.push(FileReader::open_with_options(&path, options)?);
        }

        Self::from_readers(files, false)
    }

    pub(super) fn from_readers(mut files: Vec<FileReader>, allow_empty: bool) -> Result<Self> {
        if files.is_empty() && !allow_empty {
            return Err(SdkError::InvalidPath(
                "no readable journal files".to_string(),
            ));
        }

        files.sort_by_key(FileReader::header_realtime_start);
        let boot_newest = build_directory_boot_newest(&files);
        let non_overlapping = directory_files_non_overlapping(&files);
        for reader in &files {
            reader.take_recovery_change();
        }
        let candidates = vec![None; files.len()];
        Ok(Self {
            files,
            index: usize::MAX,
            pending_realtime_seek: None,
            realtime_seek_bound: None,
            candidates,
            current_key: None,
            key_position: None,
            boundary: DirectoryBoundary::Head,
            direction: None,
            past_end: false,
            boot_newest,
            unique_cache: HashMap::new(),
            unique_cache_order: VecDeque::new(),
            unique_state: None,
            #[cfg(test)]
            unique_cache_builds: 0,
            non_overlapping,
            recovery_changed: false,
            merging: false,
        })
    }

    pub fn seek_head(&mut self) {
        self.merging = false;
        self.past_end = false;
        self.boundary = DirectoryBoundary::Head;
        self.pending_realtime_seek = None;
        self.realtime_seek_bound = None;
        self.index = usize::MAX;
        self.current_key = None;
        self.direction = None;
        self.reset_candidates();
        for reader in &mut self.files {
            reader.seek_head();
        }
    }

    pub fn seek_tail(&mut self) {
        self.merging = false;
        self.past_end = false;
        self.boundary = DirectoryBoundary::Tail;
        self.pending_realtime_seek = None;
        self.realtime_seek_bound = None;
        self.index = usize::MAX;
        self.current_key = None;
        self.direction = None;
        self.reset_candidates();
        for reader in &mut self.files {
            reader.seek_tail();
        }
    }

    pub fn seek_realtime(&mut self, usec: u64) {
        self.merging = false;
        self.past_end = false;
        self.boundary = DirectoryBoundary::None;
        self.pending_realtime_seek = Some(usec);
        self.realtime_seek_bound = None;
        self.index = usize::MAX;
        self.current_key = None;
        self.direction = None;
        self.reset_candidates();
    }

    #[expect(
        clippy::should_implement_trait,
        reason = "public API: a cursor step, not an iterator"
    )]
    pub fn next(&mut self) -> Result<bool> {
        self.step_merged(Direction::Forward)
    }

    pub fn previous(&mut self) -> Result<bool> {
        self.step_merged(Direction::Backward)
    }

    fn step_merged(&mut self, direction: Direction) -> Result<bool> {
        let index = self.index;
        let before = if self.current_key.is_some() {
            self.files.get(index).and_then(|reader| {
                reader
                    .inner
                    .with_reader(|reader| reader.get_entry_offset().ok())
            })
        } else {
            None
        };
        let result = self.step_merged_inner(direction);
        if result.is_err() {
            self.index = index;
            if let Some(offset) = before {
                let reader = &mut self.files[index];
                reader
                    .inner
                    .with_reader_mut(|reader| reader.release_object_guards());
                reader
                    .inner
                    .with_file(|file| reader.row.clear_current_best_effort(file));
                reader
                    .inner
                    .with_reader_mut(|reader| reader.set_location(Location::ResolvedEntry(offset)));
                // Other children still own valid prefetched candidates.
                self.candidates[index] = None;
            }
        }
        result
    }

    fn step_merged_inner(&mut self, direction: Direction) -> Result<bool> {
        if matches!(
            (self.boundary, direction),
            (DirectoryBoundary::Head, Direction::Backward)
                | (DirectoryBoundary::Tail, Direction::Forward)
        ) {
            return Ok(false);
        }
        if self.can_step_sequential(direction) {
            return self.step_sequential(direction);
        }

        self.merging = true;

        'retry: loop {
            self.prepare_merge_direction(direction);

            let mut best: Option<DirectoryCandidate> = None;
            for idx in 0..self.files.len() {
                self.fill_candidate(idx, direction)?;
                if self.recovery_changed {
                    self.restart_recovery_merge();
                    continue 'retry;
                }
                let Some(candidate) = self.candidates[idx] else {
                    continue;
                };
                let replace = match best {
                    None => true,
                    Some(current) => {
                        let cmp = self.compare_entry_keys(candidate.key, current.key);
                        (direction == Direction::Forward && cmp < 0)
                            || (direction == Direction::Backward && cmp > 0)
                    }
                };
                if replace {
                    best = Some(candidate);
                }
            }

            let Some(best) = best else {
                self.realtime_seek_bound = None;
                self.park_on_current_key();
                return Ok(false);
            };

            self.index = best.reader_index;
            self.current_key = Some(best.key);
            self.remember_key_position();
            self.boundary = DirectoryBoundary::None;
            self.candidates[best.reader_index] = None;
            self.realtime_seek_bound = None;
            return Ok(true);
        }
    }

    fn restart_recovery_merge(&mut self) {
        self.recovery_changed = false;
        self.boot_newest = build_directory_boot_newest(&self.files);
        self.non_overlapping = false;
        if self.current_key.is_none() {
            self.pending_realtime_seek = self.realtime_seek_bound.map(|(usec, _)| usec);
        }
        self.direction = None;
        self.reset_candidates();
    }

    fn prepare_merge_direction(&mut self, direction: Direction) {
        if let Some(usec) = self.pending_realtime_seek.take() {
            for reader in &mut self.files {
                reader.seek_realtime(usec);
            }
            self.reset_candidates();
            self.realtime_seek_bound = Some((usec, direction));
            self.direction = Some(direction);
            return;
        }

        if self.direction == Some(direction) {
            return;
        }

        let past_end = std::mem::take(&mut self.past_end);
        if let Some(current) = self.current_key {
            for reader in &mut self.files {
                reader.seek_realtime(current.realtime);
            }
        } else if past_end {
            // Each file keeps its own past-end seek location.
        } else if direction == Direction::Forward {
            for reader in &mut self.files {
                reader.seek_head();
            }
        } else {
            for reader in &mut self.files {
                reader.seek_tail();
            }
        }

        self.reset_candidates();
        self.direction = Some(direction);
    }

    fn fill_candidate(&mut self, reader_index: usize, direction: Direction) -> Result<()> {
        if self.candidates[reader_index].is_some() {
            return Ok(());
        }

        loop {
            if !self.advance_candidate_reader(reader_index, direction)? {
                return Ok(());
            }
            if self.recovery_changed {
                return Ok(());
            }
            let key = self.files[reader_index].current_directory_entry_key()?;
            if !self.candidate_matches_realtime_bound(key) {
                continue;
            }
            if !self.candidate_is_after_current(key, direction) {
                continue;
            }

            self.candidates[reader_index] = Some(DirectoryCandidate { reader_index, key });
            return Ok(());
        }
    }

    fn advance_candidate_reader(
        &mut self,
        reader_index: usize,
        direction: Direction,
    ) -> Result<bool> {
        let result = match direction {
            Direction::Forward => self.files[reader_index].next(),
            Direction::Backward => self.files[reader_index].previous(),
        };
        self.recovery_changed |= self.files[reader_index].take_recovery_change();
        result
    }

    fn candidate_matches_realtime_bound(&self, key: DirectoryEntryKey) -> bool {
        let Some((usec, seek_direction)) = self.realtime_seek_bound else {
            return true;
        };
        match seek_direction {
            Direction::Forward => key.realtime >= usec,
            Direction::Backward => key.realtime <= usec,
        }
    }

    fn candidate_is_after_current(&self, key: DirectoryEntryKey, direction: Direction) -> bool {
        let Some(current) = self.current_key else {
            return true;
        };
        let cmp = self.compare_entry_keys(key, current);
        match direction {
            Direction::Forward => cmp > 0,
            Direction::Backward => cmp < 0,
        }
    }

    fn compare_entry_keys(&self, a: DirectoryEntryKey, b: DirectoryEntryKey) -> i8 {
        if a == b {
            return 0;
        }

        if a.seqnum_id == b.seqnum_id {
            let cmp = cmp_u64(a.seqnum, b.seqnum);
            if cmp != 0 {
                return cmp;
            }
        }

        if a.boot_id == b.boot_id {
            let cmp = cmp_u64(a.monotonic, b.monotonic);
            if cmp != 0 {
                return cmp;
            }
        } else {
            let cmp = self.compare_boot_ids(a.boot_id, b.boot_id);
            if cmp != 0 {
                return cmp;
            }
        }

        let cmp = cmp_u64(a.realtime, b.realtime);
        if cmp != 0 {
            return cmp;
        }
        cmp_u64(a.xor_hash, b.xor_hash)
    }

    fn compare_boot_ids(&self, a: [u8; 16], b: [u8; 16]) -> i8 {
        let Some(a_newest) = self.boot_newest.get(&a) else {
            return 0;
        };
        let Some(b_newest) = self.boot_newest.get(&b) else {
            return 0;
        };
        if a_newest.machine_id != b_newest.machine_id {
            return 0;
        }
        cmp_u64(a_newest.realtime, b_newest.realtime)
    }

    fn reset_candidates(&mut self) {
        if self.candidates.len() != self.files.len() {
            self.candidates = vec![None; self.files.len()];
            return;
        }
        self.candidates.fill(None);
    }

    pub fn get_entry(&mut self) -> Result<Entry> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].get_entry()
    }

    pub fn visit_entry_payloads<F>(&mut self, visitor: F) -> Result<()>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].visit_entry_payloads(visitor)
    }

    pub fn clear_entry_data_state(&mut self) {
        if self.index < self.files.len() {
            self.files[self.index].clear_entry_data_state();
        }
    }

    pub fn entry_data_restart(&mut self) -> Result<()> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].entry_data_restart()
    }

    pub fn enumerate_entry_payload(&mut self) -> Result<Option<&[u8]>> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].enumerate_entry_payload()
    }

    pub fn collect_entry_payloads(&mut self, payloads: &mut Vec<Vec<u8>>) -> Result<()> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].collect_entry_payloads(payloads)
    }

    pub fn get_entry_payload(&mut self, field: &[u8]) -> Result<Option<Vec<u8>>> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].get_entry_payload(field)
    }

    pub fn get_realtime_usec(&self) -> Result<u64> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].get_realtime_usec()
    }

    pub fn get_seqnum(&self) -> Result<(u64, [u8; 16])> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        if let Some(key) = self.current_key {
            return Ok((key.seqnum, key.seqnum_id));
        }
        self.files[self.index].get_seqnum()
    }

    pub fn get_monotonic_usec(&self) -> Result<(u64, [u8; 16])> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        if let Some(key) = self.current_key {
            return Ok((key.monotonic, key.boot_id));
        }
        self.files[self.index].get_monotonic_usec()
    }

    pub fn get_cursor(&self) -> Result<String> {
        if self.index >= self.files.len() {
            return Err(SdkError::NoEntry);
        }
        self.files[self.index].get_cursor()
    }

    pub fn test_cursor(&self, cursor: &str) -> Result<bool> {
        if self.index >= self.files.len() {
            return Ok(false);
        }
        self.files[self.index].test_cursor(cursor)
    }

    /// Position each file by its native cursor indexes and select the merged boundary.
    pub fn seek_cursor_direction(&mut self, cursor: &str, direction: Direction) -> Result<()> {
        let anchor = parse::directional_cursor_anchor(cursor)
            .map_err(|err| SdkError::InvalidCursor(err.to_string()))?;
        loop {
            self.begin_cursor_seek(direction);
            let mut best: Option<usize> = None;
            let mut exact = None;
            for i in 0..self.files.len() {
                let result = self.files[i].seek_cursor_anchor(&anchor, direction);
                self.recovery_changed |= self.files[i].take_recovery_change();
                result?;
                let key = match self.files[i].current_directory_entry_key() {
                    Err(SdkError::NoEntry | SdkError::Journal(JournalError::UnsetCursor)) => {
                        continue;
                    }
                    result => result?,
                };
                self.candidates[i] = Some(DirectoryCandidate {
                    reader_index: i,
                    key,
                });
                if anchor.sequence == Some((key.seqnum_id, key.seqnum)) {
                    exact = Some(i);
                }
                if let Some(old) = best {
                    let cmp = self.compare_entry_keys(key, self.candidates[old].unwrap().key);
                    if direction == Direction::Forward && cmp < 0
                        || direction == Direction::Backward && cmp > 0
                    {
                        best = Some(i);
                    }
                } else {
                    best = Some(i);
                }
            }
            if self.recovery_changed {
                self.boot_newest = build_directory_boot_newest(&self.files);
                continue;
            }
            let Some(best) = exact.or(best) else {
                self.past_end = direction == Direction::Forward;
                return Ok(());
            };
            let key = self.candidates[best].unwrap().key;
            let next_anchor = journal_core::file::CursorAnchor {
                sequence: Some((key.seqnum_id, key.seqnum)),
                monotonic: Some((key.boot_id, key.monotonic)),
                realtime: Some(key.realtime),
            };
            for i in 0..self.files.len() {
                if i == best {
                    continue;
                }
                if let Some(candidate) = self.candidates[i] {
                    let cmp = self.compare_entry_keys(candidate.key, key);
                    if direction == Direction::Forward && cmp > 0
                        || direction == Direction::Backward && cmp < 0
                    {
                        continue;
                    }
                    self.candidates[i] = None;
                }
                let result = self.files[i].seek_cursor_anchor(&next_anchor, direction);
                self.recovery_changed |= self.files[i].take_recovery_change();
                result?;
                let candidate = match self.files[i].current_directory_entry_key() {
                    Err(SdkError::NoEntry | SdkError::Journal(JournalError::UnsetCursor)) => {
                        continue;
                    }
                    result => result?,
                };
                let cmp = self.compare_entry_keys(candidate, key);
                if direction == Direction::Forward && cmp > 0
                    || direction == Direction::Backward && cmp < 0
                {
                    self.candidates[i] = Some(DirectoryCandidate {
                        reader_index: i,
                        key: candidate,
                    });
                }
            }
            if self.recovery_changed {
                self.boot_newest = build_directory_boot_newest(&self.files);
                continue;
            }
            self.index = best;
            self.current_key = Some(key);
            self.remember_key_position();
            self.candidates[best] = None;
            return Ok(());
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
        // A seek location, not a tail: later appends to any file stay reachable.
        self.begin_cursor_seek(Direction::Forward);
        for reader in &mut self.files {
            reader.park_past_end()?;
        }
        self.past_end = true;
        Ok(())
    }

    /// Clears the directory position for a cursor seek; the files then supply
    /// the merge candidates.
    fn begin_cursor_seek(&mut self, direction: Direction) {
        self.index = self.files.len();
        self.current_key = None;
        self.boundary = DirectoryBoundary::None;
        self.pending_realtime_seek = None;
        self.realtime_seek_bound = None;
        self.reset_candidates();
        self.direction = Some(direction);
        self.merging = true;
        self.recovery_changed = false;
        self.past_end = false;
    }

    pub fn enumerate_fields(&mut self) -> Result<Vec<String>> {
        let mut fields = HashSet::new();
        for reader in &mut self.files {
            for field in reader.enumerate_fields()? {
                fields.insert(field);
            }
        }
        let mut out: Vec<_> = fields.into_iter().collect();
        out.sort();
        Ok(out)
    }

    pub fn query_unique(&mut self, field_name: &str) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        self.visit_unique_values(field_name, |value| {
            out.push(value.to_vec());
            Ok(())
        })?;
        Ok(out)
    }

    pub fn visit_unique_values<F>(&mut self, field_name: &str, mut visitor: F) -> Result<()>
    where
        F: FnMut(&[u8]) -> Result<()>,
    {
        let key = self.ensure_unique_cache(field_name)?;
        let Some(entry) = self.unique_cache.get(&key) else {
            return Err(SdkError::VerificationError(
                "directory unique cache entry disappeared".to_string(),
            ));
        };
        for payload in &entry.payloads {
            let value = strip_cached_unique_payload(field_name, payload)?;
            visitor(value)?;
        }
        Ok(())
    }

    pub fn query_unique_state(&mut self, field_name: &str) -> Result<()> {
        self.clear_unique_state();
        let key = self.ensure_unique_cache(field_name)?;
        self.unique_state = Some(DirectoryUniqueState { key, index: 0 });
        Ok(())
    }

    pub fn restart_unique_state(&mut self) {
        if let Some(state) = &mut self.unique_state {
            state.index = 0;
        }
    }

    pub fn clear_unique_state(&mut self) {
        self.unique_state = None;
        for reader in &mut self.files {
            reader.clear_unique_state();
        }
    }

    pub fn enumerate_unique_payload(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(state) = &mut self.unique_state else {
            return Ok(None);
        };
        let Some(entry) = self.unique_cache.get(&state.key) else {
            return Err(SdkError::VerificationError(
                "directory unique state references a missing cache entry".to_string(),
            ));
        };
        if state.index >= entry.payloads.len() {
            return Ok(None);
        }
        let payload = entry.payloads[state.index].clone();
        state.index += 1;
        Ok(Some(payload))
    }

    fn ensure_unique_cache(&mut self, field_name: &str) -> Result<DirectoryUniqueCacheKey> {
        let key = self.unique_cache_key(field_name);
        if self.unique_cache.contains_key(&key) {
            self.touch_unique_cache_key(&key);
            return Ok(key);
        }

        let mut payloads = self.build_unique_cache_payloads(field_name)?;
        let refreshed_key = self.unique_cache_key(field_name);
        if refreshed_key != key {
            payloads = self.build_unique_cache_payloads(field_name)?;
        }
        let final_key = if refreshed_key == key {
            key
        } else {
            refreshed_key
        };
        self.unique_cache
            .insert(final_key.clone(), DirectoryUniqueCacheEntry { payloads });
        self.touch_unique_cache_key(&final_key);
        self.enforce_unique_cache_capacity();
        #[cfg(test)]
        {
            self.unique_cache_builds += 1;
        }
        Ok(final_key)
    }

    fn touch_unique_cache_key(&mut self, key: &DirectoryUniqueCacheKey) {
        if let Some(index) = self
            .unique_cache_order
            .iter()
            .position(|existing| existing == key)
        {
            self.unique_cache_order.remove(index);
        }
        self.unique_cache_order.push_back(key.clone());
    }

    fn enforce_unique_cache_capacity(&mut self) {
        let active_key = self.unique_state.as_ref().map(|state| state.key.clone());
        let mut skipped_active = false;
        while self.unique_cache_order.len() > DIRECTORY_UNIQUE_CACHE_CAPACITY {
            let Some(evicted) = self.unique_cache_order.pop_front() else {
                break;
            };
            if active_key.as_ref() == Some(&evicted) {
                if skipped_active {
                    self.unique_cache_order.push_front(evicted);
                    break;
                }
                self.unique_cache_order.push_back(evicted);
                skipped_active = true;
                continue;
            }
            self.unique_cache.remove(&evicted);
        }
    }

    fn build_unique_cache_payloads(&mut self, field_name: &str) -> Result<Vec<Vec<u8>>> {
        let mut seen = HashSet::new();
        let mut payloads = Vec::new();
        for reader in &mut self.files {
            reader.visit_unique_values(field_name, |value| {
                if seen.insert(value.to_vec()) {
                    payloads.push(cached_unique_payload(field_name, value));
                }
                Ok(())
            })?;
        }
        Ok(payloads)
    }

    fn unique_cache_key(&self, field_name: &str) -> DirectoryUniqueCacheKey {
        DirectoryUniqueCacheKey {
            field_name: field_name.to_string(),
            files: self
                .files
                .iter()
                .map(|reader| {
                    let header = reader.effective_header();
                    DirectoryUniqueFileSignature {
                        recovery_reason: reader.recovery_status().reason,
                        file_id: header.file_id,
                        n_objects: header.n_objects,
                        n_entries: header.n_entries,
                        n_data: header.n_data,
                        n_fields: header.n_fields,
                        head_entry_seqnum: header.head_entry_seqnum,
                        tail_entry_seqnum: header.tail_entry_seqnum,
                        head_entry_realtime: header.head_entry_realtime,
                        tail_entry_realtime: header.tail_entry_realtime,
                        tail_entry_monotonic: header.tail_entry_monotonic,
                        tail_entry_boot_id: header.tail_entry_boot_id,
                    }
                })
                .collect(),
        }
    }

    #[cfg(test)]
    pub(crate) fn unique_cache_builds_for_tests(&self) -> usize {
        self.unique_cache_builds
    }

    /// Lists the boots across the directory's files, oldest first, as
    /// `journalctl --list-boots` does. A boot's first and last entries are the
    /// ones a `_BOOT_ID` match reaches from the head and from the tail of the
    /// merged directory order. It does not change matches or the read
    /// position.
    pub fn list_boots(&self) -> Result<Vec<BootInfo>> {
        self.list_boots_with_options(BootListOptions::default())
    }

    /// [`Self::list_boots`] with the given options. `header_fallback` applies
    /// only when no file in the directory has `_BOOT_ID` DATA.
    pub fn list_boots_with_options(&self, options: BootListOptions) -> Result<Vec<BootInfo>> {
        let mut merged: HashMap<[u8; 16], BootRange> = HashMap::new();
        let mut any_data = false;
        for reader in &self.files {
            let (ranges, has_data) = reader.boot_ranges()?;
            any_data |= has_data;
            for boot in ranges {
                merged
                    .entry(boot.boot_id)
                    .and_modify(|current| {
                        if self.compare_entry_keys(boot.first, current.first) < 0 {
                            current.first = boot.first;
                        }
                        if self.compare_entry_keys(boot.last, current.last) > 0 {
                            current.last = boot.last;
                        }
                    })
                    .or_insert(boot);
            }
        }
        if any_data || !options.header_fallback {
            return Ok(order_boots(merged.values().map(BootRange::times).collect()));
        }
        let mut boots = HashMap::new();
        for reader in &self.files {
            reader.scan_boot_times(&mut boots)?;
        }
        Ok(order_boots(boots.into_values().collect()))
    }

    pub fn add_match(&mut self, data: &[u8]) {
        self.invalidate_filter_candidates();
        for reader in &mut self.files {
            reader.add_match(data);
        }
    }

    pub fn add_conjunction(&mut self) -> Result<()> {
        self.invalidate_filter_candidates();
        for reader in &mut self.files {
            reader.add_conjunction()?;
        }
        Ok(())
    }

    pub fn add_disjunction(&mut self) -> Result<()> {
        self.invalidate_filter_candidates();
        for reader in &mut self.files {
            reader.add_disjunction()?;
        }
        Ok(())
    }

    pub fn flush_matches(&mut self) {
        for reader in &mut self.files {
            reader.flush_matches();
        }
        self.pending_realtime_seek = None;
        self.reset_merge_state();
    }

    fn invalidate_filter_candidates(&mut self) {
        if self.non_overlapping
            && !self.merging
            && self.direction.is_some()
            && self.current_key.is_some()
            && self.index < self.files.len()
        {
            // Sequential children have no prefetched rows to reposition.
            self.reset_candidates();
            return;
        }
        if self.current_key.is_none() && self.pending_realtime_seek.is_none() {
            self.pending_realtime_seek = self.realtime_seek_bound.map(|(usec, _)| usec);
        }
        // Revalidate changed matches from the committed key, not prefetched rows.
        // A past-end seek has no key; merging keeps each file's own seek location.
        self.merging = self.current_key.is_some() || self.past_end;
        self.direction = None;
        self.realtime_seek_bound = None;
        self.reset_candidates();
    }

    fn reset_merge_state(&mut self) {
        self.past_end = false;
        self.merging = false;
        self.index = usize::MAX;
        self.current_key = None;
        self.boundary = DirectoryBoundary::Head;
        self.direction = None;
        self.realtime_seek_bound = None;
        self.reset_candidates();
    }

    fn can_step_sequential(&self, direction: Direction) -> bool {
        if !self.non_overlapping || self.merging || self.pending_realtime_seek.is_some() {
            return false;
        }
        if self.direction.is_some_and(|current| current != direction) && self.current_key.is_some()
        {
            return false;
        }
        true
    }

    fn step_sequential(&mut self, direction: Direction) -> Result<bool> {
        if self.files.is_empty() {
            self.clear_current_directory_entry();
            return Ok(false);
        }

        if self.direction != Some(direction) {
            self.reset_sequential_direction(direction);
        }

        match direction {
            Direction::Forward => self.step_sequential_forward(),
            Direction::Backward => self.step_sequential_backward(),
        }
    }

    fn reset_sequential_direction(&mut self, direction: Direction) {
        match direction {
            Direction::Forward => {
                for reader in &mut self.files {
                    reader.seek_head();
                }
                self.index = 0;
            }
            Direction::Backward => {
                for reader in &mut self.files {
                    reader.seek_tail();
                }
                self.index = self.files.len() - 1;
            }
        }
        self.reset_candidates();
        self.current_key = None;
        self.realtime_seek_bound = None;
        self.direction = Some(direction);
    }

    fn step_sequential_forward(&mut self) -> Result<bool> {
        if self.index == usize::MAX {
            self.index = 0;
        }
        while self.index < self.files.len() {
            let advanced = self.advance_candidate_reader(self.index, Direction::Forward)?;
            if self.recovery_changed {
                self.restart_recovery_merge();
                return self.step_merged_inner(Direction::Forward);
            }
            if advanced {
                self.current_key = Some(self.files[self.index].current_directory_entry_key()?);
                self.remember_key_position();
                self.boundary = DirectoryBoundary::None;
                return Ok(true);
            }
            self.index += 1;
        }
        let result = self.finish_sequential_end();
        // Appends after end-of-data can land in any file, so later forward
        // steps merge all files from each file's own end, as libsystemd does.
        self.merging = true;
        self.reset_candidates();
        result
    }

    fn step_sequential_backward(&mut self) -> Result<bool> {
        if self.index >= self.files.len() {
            self.index = self.files.len() - 1;
        }
        loop {
            let advanced = self.advance_candidate_reader(self.index, Direction::Backward)?;
            if self.recovery_changed {
                self.restart_recovery_merge();
                return self.step_merged_inner(Direction::Backward);
            }
            if advanced {
                self.current_key = Some(self.files[self.index].current_directory_entry_key()?);
                self.remember_key_position();
                self.boundary = DirectoryBoundary::None;
                return Ok(true);
            }
            if self.index == 0 {
                break;
            }
            self.index -= 1;
        }
        self.finish_sequential_end()
    }

    fn finish_sequential_end(&mut self) -> Result<bool> {
        // The last returned key stays the location and current entry, as in
        // libsystemd, so reversing after EOF continues from it.
        self.park_on_current_key();
        Ok(false)
    }

    fn remember_key_position(&mut self) {
        self.key_position = self.files[self.index]
            .inner
            .with_reader(|reader| reader.get_entry_offset().ok())
            .map(|offset| (self.index, offset));
    }

    /// Leaves the reader of `current_key` on that entry after a failed move,
    /// or reports no current entry when it cannot be restored.
    fn park_on_current_key(&mut self) {
        self.index = usize::MAX;
        let (Some(key), Some((index, offset))) = (self.current_key, self.key_position) else {
            return;
        };
        let Some(reader) = self.files.get_mut(index) else {
            return;
        };
        if reader.current_directory_entry_key().ok() != Some(key) {
            reader
                .inner
                .with_reader_mut(|reader| reader.release_object_guards());
            reader
                .inner
                .with_file(|file| reader.row.clear_current_best_effort(file));
            reader
                .inner
                .with_reader_mut(|reader| reader.set_location(Location::ResolvedEntry(offset)));
            if reader.current_directory_entry_key().ok() != Some(key) {
                return;
            }
        }
        self.index = index;
        // The parked reader no longer owns the prefetched candidate.
        self.candidates[index] = None;
    }

    fn clear_current_directory_entry(&mut self) {
        self.index = usize::MAX;
        self.current_key = None;
        self.past_end = false;
    }
}

pub(super) fn is_journal_file_name(path: &Path) -> bool {
    path.file_name()
        .map(|name| name.as_encoded_bytes())
        .is_some_and(|name| {
            name.ends_with(b".journal")
                || name.ends_with(b".journal~")
                || name.ends_with(b".journal.zst")
                || name.ends_with(b".journal~.zst")
        })
}

/// Lists the journal files a directory read opens, sorted: files directly in
/// `path` plus files one level down in machine-id subdirectories, the layout
/// systemd uses under `/var/log/journal`. Symlinks are followed; deeper
/// directories and names without a journal suffix are ignored. Use it to act
/// on exactly the files [`DirectoryReader::open`] would read.
pub fn directory_files(path: impl AsRef<Path>) -> std::io::Result<Vec<PathBuf>> {
    collect_journal_files(path.as_ref())
}

/// Returns `paths` without the entries that name a file already listed,
/// keeping the first spelling. Two paths name the same file when they
/// canonicalize to the same path; paths that cannot be canonicalized compare
/// as written. This is the rule `SdJournalOpenFilePaths` applies.
pub fn unique_files<P: AsRef<Path>>(paths: &[P]) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(paths.len());
    let mut seen = HashSet::with_capacity(paths.len());
    for path in paths {
        let path = path.as_ref();
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if seen.insert(key) {
            out.push(path.to_path_buf());
        }
    }
    out
}

fn collect_journal_files(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries: Vec<_> = std::fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
    let mut files = Vec::new();

    for entry in &entries {
        let file_path = entry.path();
        if file_path.is_file() && is_journal_file_name(&file_path) {
            files.push(file_path);
        }
    }

    for entry in &entries {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_journal_subdir_name(&name) {
            continue;
        }
        let child_path = entry.path();
        if !child_path.is_dir() {
            continue;
        }
        let Ok(children) = std::fs::read_dir(&child_path) else {
            continue;
        };
        for child in children.flatten() {
            let file_path = child.path();
            if file_path.is_file() && is_journal_file_name(&file_path) {
                files.push(file_path);
            }
        }
    }

    files.sort();
    Ok(files)
}

fn cached_unique_payload(field_name: &str, value: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(field_name.len() + 1 + value.len());
    payload.extend_from_slice(field_name.as_bytes());
    payload.push(b'=');
    payload.extend_from_slice(value);
    payload
}

fn strip_cached_unique_payload<'a>(field_name: &str, payload: &'a [u8]) -> Result<&'a [u8]> {
    payload
        .strip_prefix(field_name.as_bytes())
        .and_then(|rest| rest.strip_prefix(b"="))
        .ok_or_else(|| {
            SdkError::VerificationError(
                "directory unique cache payload does not match requested field".to_string(),
            )
        })
}

fn is_journal_subdir_name(name: &str) -> bool {
    if name.contains('.') {
        return false;
    }
    id128_string_valid(name)
}

fn id128_string_valid(s: &str) -> bool {
    match s.len() {
        32 => s.bytes().all(|byte| byte.is_ascii_hexdigit()),
        36 => s.bytes().enumerate().all(|(idx, byte)| {
            if matches!(idx, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        }),
        _ => false,
    }
}

fn build_directory_boot_newest(files: &[FileReader]) -> HashMap<[u8; 16], DirectoryBootNewest> {
    let mut newest: HashMap<[u8; 16], DirectoryBootNewest> = HashMap::new();
    for reader in files {
        let header = reader.effective_header();
        if header.tail_entry_boot_id == [0; 16] {
            continue;
        }
        let replace = match newest.get(&header.tail_entry_boot_id) {
            None => true,
            Some(current) => header.tail_entry_monotonic > current.monotonic,
        };
        if replace {
            newest.insert(
                header.tail_entry_boot_id,
                DirectoryBootNewest {
                    machine_id: header.machine_id,
                    monotonic: header.tail_entry_monotonic,
                    realtime: header.tail_entry_realtime,
                },
            );
        }
    }
    newest
}

fn directory_files_non_overlapping(files: &[FileReader]) -> bool {
    if files.is_empty() {
        return false;
    }

    for pair in files.windows(2) {
        let previous = pair[0].cached_header().header;
        let next = pair[1].cached_header().header;
        if previous.seqnum_id != next.seqnum_id
            || previous.tail_entry_seqnum == 0
            || next.head_entry_seqnum == 0
            || previous.tail_entry_seqnum >= next.head_entry_seqnum
            || previous.tail_entry_realtime == 0
            || next.head_entry_realtime == 0
            || previous.tail_entry_realtime >= next.head_entry_realtime
        {
            return false;
        }
    }

    true
}

fn cmp_u64(a: u64, b: u64) -> i8 {
    match a.cmp(&b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}
