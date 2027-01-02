use super::mmap::MemoryMap;
use crate::error::Result;
use crate::file::{
    EntryItemsType,
    cursor::{JournalCursor, Location},
    file::{EntryDataIterator, FieldDataIterator, FieldIterator, JournalFile},
    filter::{FilterExpr, FilterSource, JournalFilter, LogicalOp},
    object::{DataObject, FieldObject},
    offset_array::Direction,
    value_guard::ValueGuard,
};
use std::num::NonZeroU64;

pub struct JournalReader<'a, M: MemoryMap> {
    cursor: JournalCursor,

    recovery_eof: Option<(Direction, u64)>,

    filter: Option<JournalFilter>,
    // Source of the installed filter. libsystemd looks DATA up by hash on
    // every movement, so the installed filter is rebuilt from its source when
    // the file grows and a movement could miss new rows.
    installed_source: Option<InstalledFilterSource>,
    field_iterator: Option<FieldIterator<'a, M>>,
    field_data_iterator: Option<FieldDataIterator<'a, M>>,
    entry_data_iterator: Option<EntryDataIterator<'a, M>>,

    field_guard: Option<ValueGuard<'a, FieldObject<&'a [u8]>>>,
    data_guard: Option<ValueGuard<'a, DataObject<&'a [u8]>>>,
    raw_payload_guard: Option<ValueGuard<'a, &'a [u8]>>,
}

#[derive(Debug)]
struct InstalledFilterSource {
    source: Vec<FilterSource>,
    entries: u64,
}

impl<M: MemoryMap> std::fmt::Debug for JournalReader<'_, M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JournalReader")
            // .field("cursor", &self.cursor)
            .field("field_guard", &self.field_guard)
            .field("data_guard", &self.data_guard)
            .finish()
    }
}

impl<M: MemoryMap> Default for JournalReader<'_, M> {
    fn default() -> Self {
        Self {
            cursor: JournalCursor::new(),
            recovery_eof: None,
            filter: None,
            installed_source: None,
            field_iterator: None,
            field_data_iterator: None,
            entry_data_iterator: None,
            field_guard: None,
            data_guard: None,
            raw_payload_guard: None,
        }
    }
}

impl<'a, M: MemoryMap> JournalReader<'a, M> {
    #[doc(hidden)]
    pub fn has_filter(&self) -> bool {
        self.filter.is_some() || self.cursor.filter_expr.is_some()
    }

    #[doc(hidden)]
    pub fn location(&self) -> Location {
        self.cursor.location
    }

    #[doc(hidden)]
    #[cold]
    #[inline(never)]
    pub fn recover_after_error(
        &mut self,
        file: &'a JournalFile<M>,
        before: Location,
        err: &crate::error::JournalError,
    ) -> Result<bool> {
        self.drop_guards();
        match file.recover_reader_tail(err) {
            Ok(true) => {
                self.cursor.reset_after_recovery(file, before)?;
                Ok(true)
            }
            result => {
                self.cursor.set_location(before);
                result
            }
        }
    }

    /// Like `recover_after_error()`, but if the tail of the file is not what is
    /// damaged, the reader stays at the damaged entry and the next step moves
    /// past it.
    #[doc(hidden)]
    #[cold]
    #[inline(never)]
    pub fn recover_or_pass_entry(
        &mut self,
        file: &'a JournalFile<M>,
        before: Location,
        err: &crate::error::JournalError,
    ) -> Result<()> {
        self.drop_guards();
        if file.recover_reader_tail(err).unwrap_or(false) {
            self.cursor.reset_after_recovery(file, before)?;
        }
        Ok(())
    }

    pub fn dump(&self, _journal_file: &'a JournalFile<M>) -> Result<String> {
        if let Some(_filter_expr) = self.cursor.filter_expr.as_ref() {
            Ok(String::from("filter expr active"))
        } else {
            Ok(String::from("no filter expr"))
        }
    }

    pub fn set_location(&mut self, location: Location) {
        self.recovery_eof = None;
        self.cursor.set_location(location)
    }

    /// Leaves a seek location after the last visible entry with no current
    /// entry; forward movement returns later appends.
    #[doc(hidden)]
    pub fn park_past_end(&mut self, file: &'a JournalFile<M>) -> Result<()> {
        self.drop_guards();
        self.recovery_eof = None;
        self.cursor.park_past_end(file)
    }

    #[doc(hidden)]
    pub fn seek_cursor_direction(
        &mut self,
        file: &'a JournalFile<M>,
        anchor: &crate::file::CursorAnchor,
        direction: Direction,
    ) -> Result<bool> {
        self.drop_guards();
        self.recovery_eof = None;
        self.install_pending_filter(file)?;
        // A cursor seek resolves against the current population, as a step does.
        self.refresh_installed_filter(file)?;
        self.cursor.seek_anchor(file, anchor, direction)
    }

    pub fn step(&mut self, journal_file: &'a JournalFile<M>, direction: Direction) -> Result<bool> {
        self.drop_guards();

        if let Some((last_direction, count)) = self.recovery_eof {
            if direction == last_direction && count == journal_file.journal_header_ref().n_entries {
                return Ok(false);
            }
        }

        if self.filter.is_some() {
            self.install_pending_filter(journal_file)?;
        }
        if self.installed_source.is_some()
            && direction == Direction::Backward
            && matches!(self.cursor.location, Location::Tail | Location::Realtime(_))
        {
            // These locations resolve against the newest population.
            self.refresh_installed_filter(journal_file)?;
        }

        if self.cursor.step(journal_file, direction)? {
            self.recovery_eof = None;
            return Ok(true);
        }
        self.step_end(journal_file, direction)
    }

    #[cold]
    #[inline(never)]
    fn step_end(&mut self, journal_file: &'a JournalFile<M>, direction: Direction) -> Result<bool> {
        if direction == Direction::Forward
            && self.refresh_installed_filter(journal_file)?
            && self.cursor.step(journal_file, direction)?
        {
            self.recovery_eof = None;
            return Ok(true);
        }
        self.step_recovery_eof(journal_file, direction)
    }

    #[cold]
    #[inline(never)]
    fn install_pending_filter(&mut self, file: &JournalFile<M>) -> Result<()> {
        let Some(filter) = self.filter.as_mut() else {
            return Ok(());
        };
        let entries = file.reader_entry_count();
        let expr = filter.build(file)?;
        let source = filter.take_source();
        self.cursor.set_filter(expr);
        self.filter = None;
        self.installed_source = Some(InstalledFilterSource { source, entries });
        Ok(())
    }

    // Rebuilds the installed filter when the entry population changed since it
    // was resolved. Returns whether a rebuild happened.
    #[cold]
    #[inline(never)]
    fn refresh_installed_filter(&mut self, file: &JournalFile<M>) -> Result<bool> {
        let Some(installed) = self.installed_source.as_mut() else {
            return Ok(false);
        };
        let entries = file.reader_entry_count();
        if entries == installed.entries || self.cursor.filter_expr.is_none() {
            return Ok(false);
        }
        let mut filter = JournalFilter::default();
        for item in &installed.source {
            match item {
                FilterSource::Match(data) => filter.add_match(data),
                FilterSource::Operation(op) => filter.set_operation(file, *op)?,
            }
        }
        let expr = filter.build(file)?;
        installed.entries = entries;
        self.cursor.set_filter(expr);
        Ok(true)
    }

    fn pending_operation(&mut self, file: &JournalFile<M>, op: LogicalOp) -> Result<()> {
        self.recovery_eof = None;
        self.filter.get_or_insert_default().set_operation(file, op)
    }

    #[cold]
    #[inline(never)]
    fn step_recovery_eof(
        &mut self,
        file: &'a JournalFile<M>,
        direction: Direction,
    ) -> Result<bool> {
        if !file.reader_recovery_active() {
            return Ok(false);
        }
        let observed = (direction, file.journal_header_ref().n_entries);
        if self.recovery_eof == Some(observed) {
            return Ok(false);
        }
        if file.refresh_reader_recovery()? {
            self.cursor
                .reset_after_recovery(file, self.cursor.location)?;
            if self.cursor.step(file, direction)? {
                self.recovery_eof = None;
                return Ok(true);
            }
        }
        self.recovery_eof = Some(observed);
        Ok(false)
    }

    /// Build the pending filter expression (if any) and return it.
    ///
    /// After `add_match` / `add_disjunction` calls, the filter is stored inside
    /// the reader in an unresolved form.  This method resolves it against
    /// `journal_file`'s hash table and returns the resulting [`FilterExpr`].
    /// On success, the internal pending filter is consumed; subsequent calls
    /// return `Ok(None)` until new matches are added. If resolution fails, the
    /// pending filter remains installed so the caller can retry or fall back.
    ///
    /// This is useful when the caller wants to drive iteration through
    /// [`JournalCursor`] directly rather than through [`JournalReader::step`].
    /// The returned filter is not installed on the reader cursor; callers that
    /// need cursor-based iteration should set it on their own cursor.
    pub fn build_filter(&mut self, journal_file: &JournalFile<M>) -> Result<Option<FilterExpr>> {
        self.drop_guards();
        if let Some(filter) = self.filter.as_mut() {
            let expr = filter.build(journal_file)?;
            self.filter = None;
            Ok(Some(expr))
        } else {
            Ok(None)
        }
    }

    pub fn add_match(&mut self, data: &[u8]) {
        self.recovery_eof = None;
        self.filter.get_or_insert_default().add_match(data);
    }

    pub fn add_conjunction(&mut self, journal_file: &'a JournalFile<M>) -> Result<()> {
        self.pending_operation(journal_file, LogicalOp::Conjunction)
    }

    pub fn add_disjunction(&mut self, journal_file: &'a JournalFile<M>) -> Result<()> {
        self.pending_operation(journal_file, LogicalOp::Disjunction)
    }

    pub fn flush_matches(&mut self) {
        self.recovery_eof = None;
        self.cursor.clear_filter();
        self.filter = None;
        self.installed_source = None;
    }

    pub fn get_realtime_usec(&self, journal_file: &'a JournalFile<M>) -> Result<u64> {
        let entry_offset = self.cursor.position()?;
        let entry_object = journal_file.entry_ref(entry_offset)?;
        Ok(entry_object.header.realtime)
    }

    pub fn get_seqnum(&self, journal_file: &'a JournalFile<M>) -> Result<(u64, [u8; 16])> {
        let entry_offset = self.cursor.position()?;
        let entry_object = journal_file.entry_ref(entry_offset)?;
        Ok((
            entry_object.header.seqnum,
            journal_file.journal_header_ref().seqnum_id,
        ))
    }

    pub fn get_entry_offset(&self) -> Result<NonZeroU64> {
        self.cursor.position()
    }

    fn drop_guards(&mut self) {
        self.field_guard.take();
        self.data_guard.take();
        self.raw_payload_guard.take();
    }

    #[doc(hidden)]
    pub fn release_object_guards(&mut self) {
        self.drop_guards();
    }

    pub fn fields_restart(&mut self) {
        self.drop_guards();
        self.field_iterator = None;
    }

    pub fn fields_enumerate(
        &mut self,
        journal_file: &'a JournalFile<M>,
    ) -> Result<Option<&ValueGuard<'_, FieldObject<&'a [u8]>>>> {
        self.drop_guards();

        if self.field_iterator.is_none() {
            self.field_iterator = Some(journal_file.fields());
        }

        if let Some(iter) = &mut self.field_iterator {
            self.field_guard = iter.next().transpose()?;
            Ok(self.field_guard.as_ref())
        } else {
            Ok(None)
        }
    }

    pub fn field_data_query_unique(
        &mut self,
        journal_file: &'a JournalFile<M>,
        field_name: &[u8],
    ) -> Result<()> {
        self.drop_guards();

        self.field_data_iterator = Some(journal_file.field_data_objects(field_name)?);
        Ok(())
    }

    pub fn field_data_restart(&mut self) {
        self.drop_guards();
        if let Some(iter) = &mut self.field_data_iterator {
            iter.restart();
        }
    }

    pub fn field_data_clear(&mut self) {
        self.drop_guards();
        self.field_data_iterator = None;
    }

    pub fn field_data_enumerate(
        &mut self,
        _: &'a JournalFile<M>,
    ) -> Result<Option<&ValueGuard<'_, DataObject<&'a [u8]>>>> {
        self.drop_guards();

        if let Some(iter) = &mut self.field_data_iterator {
            self.data_guard = iter.next().transpose()?;
            Ok(self.data_guard.as_ref())
        } else {
            Ok(None)
        }
    }

    pub fn entry_data_restart(&mut self) {
        self.drop_guards();
        self.entry_data_iterator = None;
    }

    pub fn entry_data_enumerate(
        &mut self,
        journal_file: &'a JournalFile<M>,
    ) -> Result<Option<&ValueGuard<'_, DataObject<&'a [u8]>>>> {
        self.drop_guards();

        if self.entry_data_iterator.is_none() {
            let entry_offset = self.cursor.position()?;
            self.entry_data_iterator = Some(journal_file.entry_data_objects(entry_offset)?);
        }

        if let Some(iter) = &mut self.entry_data_iterator {
            self.data_guard = iter.next().transpose()?;
            Ok(self.data_guard.as_ref())
        } else {
            Ok(None)
        }
    }

    pub fn data_object_at(
        &mut self,
        journal_file: &'a JournalFile<M>,
        data_offset: NonZeroU64,
    ) -> Result<&ValueGuard<'_, DataObject<&'a [u8]>>> {
        self.drop_guards();
        self.data_guard = Some(journal_file.data_ref(data_offset)?);
        Ok(self.data_guard.as_ref().expect("data guard is present"))
    }

    #[doc(hidden)]
    pub fn raw_data_payload_at(
        &mut self,
        journal_file: &'a JournalFile<M>,
        context: crate::file::file::DataPayloadReadContext,
        info: crate::file::file::DataPayloadObjectInfo,
        data_offset: NonZeroU64,
    ) -> Result<&[u8]> {
        self.drop_guards();
        let guard = journal_file.raw_data_payload_ref_with_info(context, data_offset, info)?;
        self.raw_payload_guard = Some(guard);
        Ok(**self
            .raw_payload_guard
            .as_ref()
            .expect("raw payload guard is present"))
    }

    pub fn entry_data_offsets(
        &self,
        journal_file: &'a JournalFile<M>,
        data_offsets: &mut Vec<NonZeroU64>,
    ) -> Result<()> {
        let entry_offset = self.cursor.position()?;
        let entry_guard = journal_file.entry_ref(entry_offset)?;

        match &entry_guard.items {
            EntryItemsType::Regular(items) => {
                for item in items.iter() {
                    if let Some(offset) = NonZeroU64::new(item.object_offset) {
                        data_offsets.push(offset);
                    }
                }
            }
            EntryItemsType::Compact(items) => {
                for item in items.iter() {
                    if let Some(offset) = NonZeroU64::new(item.object_offset as u64) {
                        data_offsets.push(offset);
                    }
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::{JournalFileOptions, JournalWriter, MmapMut};
    use tempfile::TempDir;

    fn test_uuid(seed: u8) -> uuid::Uuid {
        uuid::Uuid::from_bytes([seed; 16])
    }

    fn create_test_journal() -> (TempDir, JournalFile<MmapMut>) {
        let dir = TempDir::new().expect("create temp dir");
        let journal_dir = dir.path().join("journals");
        std::fs::create_dir_all(&journal_dir).expect("create journal dir");
        let path = journal_dir.join("system.journal");
        let repo_file =
            crate::repository::File::from_path(&path).expect("test journal path should parse");

        let mut journal_file = JournalFile::create(
            &repo_file,
            JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3)),
        )
        .expect("create journal");
        let mut writer =
            JournalWriter::new(&mut journal_file, 1, test_uuid(4)).expect("create writer");
        let payloads = [b"MESSAGE=test".as_slice(), b"PRIORITY=6".as_slice()];
        writer
            .add_entry(&mut journal_file, &payloads, 1_000_000, 100)
            .expect("write entry");

        (dir, journal_file)
    }

    #[test]
    fn build_filter_returns_expr_and_consumes_pending_filter() {
        let (_dir, journal_file) = create_test_journal();
        let mut reader = JournalReader::<MmapMut>::default();
        reader.add_match(b"MESSAGE=test");

        let expr = reader
            .build_filter(&journal_file)
            .expect("build filter")
            .expect("resolved filter expr");

        assert!(!matches!(expr, FilterExpr::None));
        assert!(reader.filter.is_none(), "pending filter should be consumed");
        assert!(
            reader
                .build_filter(&journal_file)
                .expect("second build")
                .is_none()
        );
    }

    #[test]
    fn build_filter_failure_keeps_pending_filter() {
        let (_dir, journal_file) = create_test_journal();
        let mut reader = JournalReader::<MmapMut> {
            filter: Some(JournalFilter::default()),
            ..Default::default()
        };

        assert!(reader.build_filter(&journal_file).is_err());
        assert!(
            reader.filter.is_some(),
            "pending filter should remain after build failure"
        );
        assert!(reader.build_filter(&journal_file).is_err());
    }
}
