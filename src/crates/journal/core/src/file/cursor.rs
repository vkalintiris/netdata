use super::mmap::MemoryMap;
use crate::error::{JournalError, Result};
use crate::file::{file::JournalFile, filter::FilterExpr, offset_array, offset_array::Direction};
use std::num::NonZeroU64;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Location {
    Head,
    Tail,
    Realtime(u64),
    Monotonic(u64, [u8; 16]),
    Seqnum(u64, Option<[u8; 16]>),
    XorHash(u64),
    ResolvedEntry(NonZeroU64),
}

impl Default for Location {
    fn default() -> Self {
        Self::Head
    }
}

#[derive(Debug)]
pub struct JournalCursor {
    pub location: Location,
    pub filter_expr: Option<FilterExpr>,
    pub array_cursor: Option<offset_array::Cursor>,
    /// Set by a cursor seek past the last entry: the location rests on the
    /// last entry without making it current, so forward movement returns later
    /// appends and backward movement returns that entry, as libsystemd's seek
    /// location does.
    past_end: bool,
    /// Set when a filter is installed while `past_end` holds: the parked entry
    /// was chosen under the previous filter and may not match the new one.
    past_end_refilter: bool,
}

impl JournalCursor {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            location: Location::Head,
            filter_expr: None,
            array_cursor: None,
            past_end: false,
            past_end_refilter: false,
        }
    }

    pub fn set_location(&mut self, location: Location) {
        self.location = location;
        self.array_cursor = None;
        self.past_end = false;
        self.past_end_refilter = false;
        if matches!(location, Location::ResolvedEntry(_)) {
            if let Some(filter) = &mut self.filter_expr {
                filter.invalidate_position();
            }
        }
    }

    pub fn set_filter(&mut self, mut filter_expr: FilterExpr) {
        self.past_end_refilter |= self.past_end;
        if matches!(self.location, Location::ResolvedEntry(_)) {
            filter_expr.invalidate_position();
        }
        self.filter_expr = Some(filter_expr);
    }

    pub fn clear_filter(&mut self) {
        self.filter_expr = None;
        self.array_cursor = None;
        self.set_location(Location::Head);
    }

    #[inline]
    pub fn step<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<bool> {
        // Movement resolves from the parked entry; only a failed move keeps the
        // past-end location.
        let past_end = std::mem::take(&mut self.past_end);
        let refilter = std::mem::take(&mut self.past_end_refilter);
        if past_end && direction == Direction::Backward {
            if refilter || self.filter_expr.is_some() {
                return self.step_back_refiltered(journal_file);
            }
            return Ok(true);
        }
        let result = self.step_recovering(journal_file, direction);
        if !matches!(result, Ok(true)) {
            self.past_end = past_end;
            self.past_end_refilter = refilter;
        }
        result
    }

    /// Backward from a past-end location under a filter: the parked entry is
    /// the last entry in the file, so the result is the last entry at or
    /// before it that matches the current filter. A failure keeps the
    /// past-end location. Rare, so it probes with two ordinary steps.
    #[cold]
    #[inline(never)]
    fn step_back_refiltered<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
    ) -> Result<bool> {
        let parked = self.location;
        let result = self.step_back_refiltered_inner(journal_file, parked);
        if result.is_err() {
            self.set_location(parked);
            self.past_end = true;
            self.past_end_refilter = true;
        }
        result
    }

    fn step_back_refiltered_inner<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        parked: Location,
    ) -> Result<bool> {
        let before = if self.step_recovering(journal_file, Direction::Backward)? {
            Some(self.location)
        } else {
            self.set_location(Location::Head);
            None
        };
        // The parked entry itself wins if it matches: it is the first match
        // after `before`.
        if self.step_recovering(journal_file, Direction::Forward)? && self.location == parked {
            return Ok(true);
        }
        match before {
            Some(location) => {
                self.set_location(location);
                Ok(true)
            }
            None => {
                self.set_location(parked);
                self.past_end = true;
                self.past_end_refilter = true;
                Ok(false)
            }
        }
    }

    /// Leaves a seek location after the last visible entry, with no current
    /// entry. An empty population leaves the head, which behaves the same.
    /// The location rests on the last entry regardless of the filter, so a
    /// filter installed later still sees every entry before it.
    pub fn park_past_end<M: MemoryMap>(&mut self, journal_file: &JournalFile<M>) -> Result<()> {
        let mut filter = self.filter_expr.take();
        self.set_location(Location::Tail);
        let parked = self.step(journal_file, Direction::Backward);
        if let Some(filter) = &mut filter {
            filter.invalidate_position();
        }
        self.filter_expr = filter;
        if parked? {
            self.past_end = true;
        } else {
            self.set_location(Location::Head);
        }
        Ok(())
    }

    /// One move, with the damaged-tail recovery and single retry every
    /// movement path shares.
    #[inline]
    fn step_recovering<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<bool> {
        let result = self.step_inner(journal_file, direction);
        if matches!(result, Ok(true)) {
            return Ok(true);
        }
        self.step_recovery(journal_file, direction, result)
    }

    #[cold]
    #[inline(never)]
    fn step_recovery<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
        result: Result<bool>,
    ) -> Result<bool> {
        let before = self.location;
        match result {
            Err(err) if journal_file.recover_reader_tail(&err)? => {
                self.reset_after_recovery(journal_file, before)?;
                self.step_inner(journal_file, direction)
            }
            other => other,
        }
    }

    pub(super) fn reset_after_recovery<M: MemoryMap>(
        &mut self,
        file: &JournalFile<M>,
        before: Location,
    ) -> Result<()> {
        self.location = before;
        self.array_cursor = None;
        if let Some(filter) = &mut self.filter_expr {
            filter.refresh_recovery(file)?;
        }
        Ok(())
    }

    fn step_inner<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<bool> {
        let new_location = if self.filter_expr.is_some() {
            self.resolve_filter_location(journal_file, direction)?
        } else {
            self.resolve_array_cursor(journal_file, direction)?
        };

        if let Some(location) = new_location {
            self.location = location;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn position(&self) -> Result<NonZeroU64> {
        if self.past_end {
            return Err(JournalError::UnsetCursor);
        }
        match self.location {
            Location::ResolvedEntry(entry_offset) => Ok(entry_offset),
            _ => Err(JournalError::UnsetCursor),
        }
    }

    fn entry_list<M: MemoryMap>(
        journal_file: &JournalFile<M>,
    ) -> Result<Option<offset_array::List>> {
        if journal_file.reader_entry_count() == 0 {
            return Ok(None);
        }
        journal_file
            .entry_list()
            .map(Some)
            .ok_or(JournalError::ObjectExceedsFileBounds)
    }

    fn store_array_cursor_value<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        cursor: offset_array::Cursor,
        direction: Direction,
    ) -> Result<Option<Location>> {
        let Some((cursor, offset)) = cursor.materialize_value(journal_file, direction)? else {
            return Ok(None);
        };
        self.array_cursor = Some(cursor);
        Ok(Some(Location::ResolvedEntry(offset)))
    }

    fn resolve_head_array<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
    ) -> Result<Option<Location>> {
        let Some(list) = Self::entry_list(journal_file)? else {
            return Ok(None);
        };
        let cursor = list.cursor_head();
        self.store_array_cursor_value(journal_file, cursor, Direction::Forward)
    }

    fn resolve_tail_array<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
    ) -> Result<Option<Location>> {
        let Some(entry_list) = Self::entry_list(journal_file)? else {
            return Ok(None);
        };
        let cursor = entry_list.cursor_tail(journal_file)?;
        self.store_array_cursor_value(journal_file, cursor, Direction::Backward)
    }

    fn realtime_array_cursor<M: MemoryMap>(
        journal_file: &JournalFile<M>,
        realtime: u64,
        direction: Direction,
    ) -> Result<Option<offset_array::Cursor>> {
        let Some(entry_list) = Self::entry_list(journal_file)? else {
            return Ok(None);
        };
        let predicate = |entry_offset| {
            let entry_object = journal_file.entry_ref(entry_offset)?;
            Ok(match direction {
                Direction::Forward => entry_object.header.realtime < realtime,
                Direction::Backward => entry_object.header.realtime <= realtime,
            })
        };

        entry_list.directed_partition_point(journal_file, predicate, direction)
    }

    fn resolve_realtime_array<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        realtime: u64,
        direction: Direction,
    ) -> Result<Option<Location>> {
        let Some(cursor) = Self::realtime_array_cursor(journal_file, realtime, direction)? else {
            return Ok(None);
        };
        self.store_array_cursor_value(journal_file, cursor, direction)
    }

    fn step_array_cursor<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<Option<Location>> {
        if self.array_cursor.is_none() {
            return self.resolve_missing_array_cursor(journal_file, direction);
        }
        let cursor = self
            .array_cursor
            .as_ref()
            .ok_or(JournalError::UnsetCursor)?;
        let next = match direction {
            Direction::Forward => cursor.next(journal_file)?,
            Direction::Backward => cursor.previous(journal_file)?,
        };
        let Some(next) = next else {
            return self.array_cursor_end(journal_file, direction);
        };
        self.store_array_cursor_value(journal_file, next, direction)
    }

    // The array cursor keeps the population it was resolved against; like
    // libsystemd, continue into entries appended since then.
    #[cold]
    #[inline(never)]
    fn array_cursor_end<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<Option<Location>> {
        let list_items = self.array_cursor.as_ref().map_or(0, |c| c.list_items());
        if direction == Direction::Forward
            && journal_file.reader_entry_count() as usize != list_items
        {
            return self.resolve_missing_array_cursor(journal_file, direction);
        }
        Ok(None)
    }

    #[cold]
    #[inline(never)]
    fn resolve_missing_array_cursor<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<Option<Location>> {
        let offset = self.position()?;
        let Some(list) = Self::entry_list(journal_file)? else {
            return Ok(None);
        };
        let predicate = |candidate| {
            Ok(if direction == Direction::Forward {
                candidate <= offset
            } else {
                candidate < offset
            })
        };
        let Some(cursor) = list.directed_partition_point(journal_file, predicate, direction)?
        else {
            return Ok(None);
        };
        self.store_array_cursor_value(journal_file, cursor, direction)
    }

    fn resolve_array_cursor<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<Option<Location>> {
        match (self.location, direction) {
            (Location::Head, Direction::Forward) => self.resolve_head_array(journal_file),
            (Location::Head, Direction::Backward) => Ok(None),
            (Location::Tail, Direction::Forward) => Ok(None),
            (Location::Tail, Direction::Backward) => self.resolve_tail_array(journal_file),
            (Location::Realtime(realtime), direction) => {
                self.resolve_realtime_array(journal_file, realtime, direction)
            }
            (Location::ResolvedEntry(_), direction) => {
                self.step_array_cursor(journal_file, direction)
            }
            _ => Err(JournalError::InvalidQueryConfiguration),
        }
    }

    fn filter_expr_mut(&mut self) -> Result<&mut FilterExpr> {
        self.filter_expr
            .as_mut()
            .ok_or(JournalError::InvalidQueryConfiguration)
    }

    fn filter_head<M: MemoryMap>(
        filter_expr: &mut FilterExpr,
        journal_file: &JournalFile<M>,
    ) -> Result<Option<Location>> {
        Ok(filter_expr
            .head()
            .next(journal_file, NonZeroU64::MIN)?
            .map(Location::ResolvedEntry))
    }

    fn filter_tail<M: MemoryMap>(
        filter_expr: &mut FilterExpr,
        journal_file: &JournalFile<M>,
    ) -> Result<Option<Location>> {
        Ok(filter_expr
            .tail(journal_file)?
            .previous(journal_file, NonZeroU64::MAX)?
            .map(Location::ResolvedEntry))
    }

    fn resolve_filter_at_offset<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
        entry_offset: NonZeroU64,
    ) -> Result<Option<Location>> {
        Ok(self
            .filter_expr_mut()?
            .seek_realtime(journal_file, entry_offset, direction)?
            .map(Location::ResolvedEntry))
    }

    fn resolve_filter_realtime<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        realtime: u64,
        direction: Direction,
    ) -> Result<Option<Location>> {
        let Some(cursor) = Self::realtime_array_cursor(journal_file, realtime, direction)? else {
            return Ok(None);
        };
        let Some(entry_offset) = cursor.value(journal_file)? else {
            return Ok(None);
        };
        self.resolve_filter_at_offset(journal_file, direction, entry_offset)
    }

    fn filter_after_resolved<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        location_offset: NonZeroU64,
    ) -> Result<Option<Location>> {
        Ok(self
            .filter_expr_mut()?
            .next(journal_file, location_offset.saturating_add(1))?
            .map(Location::ResolvedEntry))
    }

    fn filter_before_resolved<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        location_offset: NonZeroU64,
    ) -> Result<Option<Location>> {
        let Some(needle_offset) = NonZeroU64::new(location_offset.get() - 1) else {
            return Ok(None);
        };
        Ok(self
            .filter_expr_mut()?
            .previous(journal_file, needle_offset)?
            .map(Location::ResolvedEntry))
    }

    fn resolve_filter_location<M: MemoryMap>(
        &mut self,
        journal_file: &JournalFile<M>,
        direction: Direction,
    ) -> Result<Option<Location>> {
        match (self.location, direction) {
            (Location::Head, Direction::Forward) => {
                if journal_file.reader_entry_count() == 0 {
                    return Ok(None);
                }
                Self::filter_head(self.filter_expr_mut()?, journal_file)
            }
            (Location::Head, Direction::Backward) => Ok(None),
            (Location::Tail, Direction::Forward) => Ok(None),
            (Location::Tail, Direction::Backward) => {
                if journal_file.reader_entry_count() == 0 {
                    return Ok(None);
                }
                Self::filter_tail(self.filter_expr_mut()?, journal_file)
            }
            (Location::Realtime(realtime), direction) => {
                self.resolve_filter_realtime(journal_file, realtime, direction)
            }
            (Location::ResolvedEntry(offset), Direction::Forward) => {
                self.filter_after_resolved(journal_file, offset)
            }
            (Location::ResolvedEntry(offset), Direction::Backward) => {
                self.filter_before_resolved(journal_file, offset)
            }
            _ => Err(JournalError::InvalidQueryConfiguration),
        }
    }
}
