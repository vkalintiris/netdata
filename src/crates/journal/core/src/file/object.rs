use crate::error::{JournalError, Result};
use crate::file::object_compression::{
    clear_compression_error, decompress_lz4_payload, decompress_xz_payload, decompress_zstd_payload,
};
use crate::file::offset_array::{Cursor, InlinedCursor, List};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
#[cfg(test)]
#[path = "object_header_tests.rs"]
mod header_tests;
use zerocopy::{
    ByteSlice, ByteSliceMut, FromBytes, Immutable, IntoBytes, KnownLayout, Ref, SplitByteSlice,
    SplitByteSliceMut,
};

pub use super::object_hash::{
    DataHashTable, FieldHashTable, HashTable, HashTableMut, HashableObject, HashableObjectMut,
};

pub trait JournalObject<B: SplitByteSlice>: Sized {
    /// Expected wire type for typed file reads; custom parsers may omit the hint.
    const EXPECTED_TYPE: Option<ObjectType> = None;
    /// Create a new journal object from a byte slice
    fn from_data(data: B, is_compact: bool) -> Option<Self>;
}

pub trait JournalObjectMut<B: SplitByteSliceMut>: JournalObject<B> {
    /// Create a new journal object from a byte slice
    fn from_data_mut(data: B, is_compact: bool) -> Option<Self>;
}

pub enum HeaderIncompatibleFlags {
    CompressedXz = 1 << 0,
    CompressedLz4 = 1 << 1,
    KeyedHash = 1 << 2,
    CompressedZstd = 1 << 3,
    Compact = 1 << 4,
}

/// Every incompatible flag this crate can read and append to; systemd refuses
/// files carrying any other incompatible flag in both modes.
pub(crate) const SUPPORTED_INCOMPATIBLE_FLAGS: u32 = HeaderIncompatibleFlags::CompressedXz as u32
    | HeaderIncompatibleFlags::CompressedLz4 as u32
    | HeaderIncompatibleFlags::KeyedHash as u32
    | HeaderIncompatibleFlags::CompressedZstd as u32
    | HeaderIncompatibleFlags::Compact as u32;

pub enum HeaderCompatibleFlags {
    Sealed = 1 << 0,
    TailEntryBootId = 1 << 1,
    SealedContinuous = 1 << 2,
}

/// systemd's `VALID_REALTIME` and `VALID_MONOTONIC` bound (journal-file.h).
#[doc(hidden)]
pub const TIMESTAMP_LIMIT_USEC: u64 = 1 << 55;

#[doc(hidden)]
pub fn valid_realtime(usec: u64) -> bool {
    usec > 0 && usec < TIMESTAMP_LIMIT_USEC
}

#[doc(hidden)]
pub fn valid_monotonic(usec: u64) -> bool {
    usec < TIMESTAMP_LIMIT_USEC
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalState {
    Offline = 0,
    Online = 1,
    Archived = 2,
}

impl TryFrom<u8> for JournalState {
    type Error = JournalError;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(JournalState::Offline),
            1 => Ok(JournalState::Online),
            2 => Ok(JournalState::Archived),
            _ => Err(JournalError::InvalidJournalFileState),
        }
    }
}

impl std::fmt::Display for JournalState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JournalState::Offline => write!(f, "OFFLINE"),
            JournalState::Online => write!(f, "ONLINE"),
            JournalState::Archived => write!(f, "ARCHIVED"),
        }
    }
}

#[derive(Default, Debug, Clone, Copy, FromBytes, IntoBytes, Immutable, KnownLayout)]
#[repr(C)]
pub struct JournalHeader {
    pub signature: [u8; 8],                          // "LPKSHHRH"
    pub compatible_flags: u32,                       // Compatible extension flags
    pub incompatible_flags: u32,                     // Incompatible extension flags
    pub state: u8,                                   // File state (offline=0, online=1, archived=2)
    pub reserved: [u8; 7],                           // Reserved space
    pub file_id: [u8; 16],                           // Unique ID for this file
    pub machine_id: [u8; 16],                        // Machine ID this belongs to
    pub tail_entry_boot_id: [u8; 16],                // Boot ID of the last entry
    pub seqnum_id: [u8; 16],                         // Sequence number ID
    pub header_size: u64,                            // Size of the header (272 in v260+)
    pub arena_size: u64,                             // Size of the data arena
    pub data_hash_table_offset: Option<NonZeroU64>,  // Offset of the data hash table
    pub data_hash_table_size: Option<NonZeroU64>,    // Size of the data hash table
    pub field_hash_table_offset: Option<NonZeroU64>, // Offset of the field hash table
    pub field_hash_table_size: Option<NonZeroU64>,   // Size of the field hash table
    pub tail_object_offset: Option<NonZeroU64>,      // Offset of the last object
    pub n_objects: u64,                              // Number of objects
    pub n_entries: u64,                              // Number of entries
    pub tail_entry_seqnum: u64,                      // Sequence number of the last entry
    pub head_entry_seqnum: u64,                      // Sequence number of the first entry
    pub entry_array_offset: Option<NonZeroU64>,      // Offset of the entry array
    pub head_entry_realtime: u64,                    // Realtime timestamp of the first entry
    pub tail_entry_realtime: u64,                    // Realtime timestamp of the last entry
    pub tail_entry_monotonic: u64,                   // Monotonic timestamp of the last entry
    // Added in 187
    pub n_data: u64,   // Number of data objects
    pub n_fields: u64, // Number of field objects
    // Added in 189
    pub n_tags: u64,         // Number of tag objects
    pub n_entry_arrays: u64, // Number of entry array objects
    // Added in 246
    pub data_hash_chain_depth: u64, // Deepest chain in data hash table
    pub field_hash_chain_depth: u64, // Deepest chain in field hash table
    // Added in 252
    pub tail_entry_array_offset: u32, // Offset to the tail entry array
    pub tail_entry_array_n_entries: u32, // Number of entries in the tail entry array
    // Added in 254
    pub tail_entry_offset: u64, // Offset to the tail entry
}

impl JournalHeader {
    fn declared_arena_end(&self) -> Result<u64> {
        if self.header_size < 208 || !self.header_size.is_multiple_of(8) {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        self.header_size
            .checked_add(self.arena_size)
            .ok_or(JournalError::ObjectExceedsFileBounds)
    }

    /// Bounds mappings without requiring a live writer's future allocation to exist.
    pub(super) fn validate_reader_mappings(&self, file_size: u64) -> Result<()> {
        let end = self.declared_arena_end()?.min(file_size);
        if self.header_size > end {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        for (offset, size) in [
            (self.data_hash_table_offset, self.data_hash_table_size),
            (self.field_hash_table_offset, self.field_hash_table_size),
        ] {
            match (offset, size) {
                (None, None) => {}
                (Some(offset), Some(size)) => {
                    let offset = offset.get();
                    let size = size.get();
                    if offset < self.header_size
                        || offset - self.header_size < 16
                        || offset % 8 != 0
                        || size < 16
                        || size % 16 != 0
                        || offset > end
                        || size > end - offset
                    {
                        return Err(JournalError::ObjectExceedsFileBounds);
                    }
                }
                _ => return Err(JournalError::InvalidObjectLocation),
            }
        }
        Ok(())
    }

    /// Validates stable declared extents for writer-excluded capture and recovery.
    #[doc(hidden)]
    pub fn validated_arena_end(&self, file_size: u64) -> Result<u64> {
        self.validate_reader_mappings(file_size)?;
        let end = self.declared_arena_end()?;
        if end > file_size {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        self.validate_header_population()?;
        let tail = self.tail_object_offset.map_or(0, NonZeroU64::get);
        if (tail == 0) != (self.n_objects == 0) {
            return Err(JournalError::InvalidObjectLocation);
        }
        for (offset, size) in [
            (self.tail_object_offset, size_of::<ObjectHeader>() as u64),
            (
                self.entry_array_offset,
                size_of::<OffsetArrayObjectHeader>() as u64,
            ),
        ] {
            if let Some(offset) = offset {
                self.validate_arena_object(offset.get(), size, end)?;
            }
        }
        for offset in [self.data_hash_table_offset, self.field_hash_table_offset]
            .into_iter()
            .flatten()
        {
            if offset.get() - 16 > tail {
                return Err(JournalError::ObjectExceedsFileBounds);
            }
        }
        if self.tail_entry_array_hint_usable() && self.tail_entry_array_offset != 0 {
            let item_size = if self.has_incompatible_flag(HeaderIncompatibleFlags::Compact) {
                size_of::<u32>()
            } else {
                size_of::<u64>()
            } as u64;
            let size = size_of::<OffsetArrayObjectHeader>() as u64
                + u64::from(self.tail_entry_array_n_entries) * item_size;
            self.validate_arena_object(u64::from(self.tail_entry_array_offset), size, end)?;
        }
        if self.header_size >= 272 && self.tail_entry_offset != 0 {
            self.validate_arena_object(
                self.tail_entry_offset,
                size_of::<EntryObjectHeader>() as u64,
                end,
            )?;
        }
        Ok(end)
    }

    fn validate_header_population(&self) -> Result<()> {
        if self.n_objects > self.arena_size / size_of::<ObjectHeader>() as u64
            || self.n_entries > self.n_objects
        {
            return Err(JournalError::InvalidObjectLocation);
        }
        // Object types are disjoint; subtraction also avoids aggregate overflow.
        // Each present hash-table offset declares one object without a count field.
        let mut remaining = self.n_objects - self.n_entries;
        for (end, count) in [
            (120, u64::from(self.data_hash_table_offset.is_some())),
            (136, u64::from(self.field_hash_table_offset.is_some())),
            (216, self.n_data),
            (224, self.n_fields),
            (232, self.n_tags),
            (240, self.n_entry_arrays),
        ] {
            if self.header_size < end {
                continue;
            }
            if count > remaining {
                return Err(JournalError::InvalidObjectLocation);
            }
            remaining -= count;
        }
        self.validate_array_population()
    }

    fn validate_array_population(&self) -> Result<()> {
        if self.header_size >= 240 && self.n_entry_arrays < self.minimum_entry_arrays() {
            return Err(JournalError::InvalidObjectLocation);
        }
        if !self.tail_entry_array_hint_usable() {
            return Ok(());
        }
        let first = self.entry_array_offset.map_or(0, NonZeroU64::get);
        let offset = u64::from(self.tail_entry_array_offset);
        let count = u64::from(self.tail_entry_array_n_entries);
        if first > offset || (first == 0 && offset != 0) {
            return Err(JournalError::InvalidObjectLocation);
        }
        if (offset == 0) != (count == 0) || count > self.n_entries {
            return Err(JournalError::InvalidObjectLocation);
        }
        Ok(())
    }

    // The first and cached tail may name the same array; DATA arrays can add more.
    fn minimum_entry_arrays(&self) -> u64 {
        let first = self.entry_array_offset.map_or(0, NonZeroU64::get);
        let tail = if self.tail_entry_array_hint_usable() {
            u64::from(self.tail_entry_array_offset)
        } else {
            0
        };
        u64::from(first != 0) + u64::from(tail != 0 && tail != first)
    }

    fn validate_arena_object(&self, offset: u64, size: u64, end: u64) -> Result<()> {
        if offset < self.header_size
            || !offset.is_multiple_of(8)
            || offset > self.tail_object_offset.map_or(0, NonZeroU64::get)
            || offset > end
            || size > end - offset
        {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        Ok(())
    }

    /// Header refusals systemd applies on every open, read-only or writable
    /// (journal-file.c journal_file_verify_header).
    #[doc(hidden)]
    pub fn validate_open_state(&self) -> Result<()> {
        if self.state > JournalState::Archived as u8 {
            return Err(JournalError::InvalidJournalFileState);
        }
        if self.has_compatible_flag(HeaderCompatibleFlags::Sealed) && self.header_size < 240 {
            return Err(JournalError::InvalidJournalFileState);
        }
        Ok(())
    }

    /// Empty files may inherit a sequence counter, but not per-file ENTRY state.
    #[doc(hidden)]
    pub fn validate_empty_entry_metadata(&self) -> Result<()> {
        if self.n_entries != 0 {
            return Ok(());
        }
        if self.head_entry_seqnum != 0
            || self.entry_array_offset.is_some()
            || self.head_entry_realtime != 0
            || self.tail_entry_realtime != 0
            || self.tail_entry_monotonic != 0
            || (self.header_size >= 264
                && (self.tail_entry_array_offset != 0 || self.tail_entry_array_n_entries != 0))
            || (self.header_size >= 272 && self.tail_entry_offset != 0)
            || (self.header_size >= 272
                && self.has_compatible_flag(HeaderCompatibleFlags::TailEntryBootId)
                && self.tail_entry_boot_id != [0; 16])
        {
            return Err(JournalError::InvalidObjectLocation);
        }
        Ok(())
    }
    /// Whether the 32-bit tail entry array hint can name every array. Writers,
    /// systemd's included, truncate offsets at or above 4 GiB, so regular files
    /// written past that size carry a wrong hint.
    #[doc(hidden)]
    pub fn tail_entry_array_hint_usable(&self) -> bool {
        const LIMIT: u64 = 1 << 32;
        self.header_size >= 264
            && self.header_size <= LIMIT
            && self.arena_size <= LIMIT - self.header_size
    }

    pub fn has_incompatible_flag(&self, flag: HeaderIncompatibleFlags) -> bool {
        (self.incompatible_flags & flag as u32) != 0
    }

    pub fn has_compatible_flag(&self, flag: HeaderCompatibleFlags) -> bool {
        (self.compatible_flags & flag as u32) != 0
    }
}

pub enum ObjectFlags {
    CompressedXz = 1 << 0,
    CompressedLz4 = 1 << 1,
    CompressedZstd = 1 << 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ObjectType {
    Unused = 0,
    Data = 1,
    Field = 2,
    Entry = 3,
    DataHashTable = 4,
    FieldHashTable = 5,
    EntryArray = 6,
    Tag = 7,
}

impl TryFrom<u8> for ObjectType {
    type Error = JournalError;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(ObjectType::Unused),
            1 => Ok(ObjectType::Data),
            2 => Ok(ObjectType::Field),
            3 => Ok(ObjectType::Entry),
            4 => Ok(ObjectType::DataHashTable),
            5 => Ok(ObjectType::FieldHashTable),
            6 => Ok(ObjectType::EntryArray),
            7 => Ok(ObjectType::Tag),
            _ => Err(JournalError::InvalidObjectType),
        }
    }
}

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct ObjectHeader {
    pub type_: u8,
    pub flags: u8,
    pub reserved: [u8; 6],
    pub size: u64,
}

impl ObjectHeader {
    pub fn xz_compressed(&self) -> bool {
        (self.flags & ObjectFlags::CompressedXz as u8) != 0
    }

    pub fn lz4_compressed(&self) -> bool {
        (self.flags & ObjectFlags::CompressedLz4 as u8) != 0
    }

    pub fn zstd_compressed(&self) -> bool {
        (self.flags & ObjectFlags::CompressedZstd as u8) != 0
    }

    pub fn is_compressed(&self) -> bool {
        self.zstd_compressed() | self.lz4_compressed() | self.xz_compressed()
    }

    pub fn aligned_size(&self) -> u64 {
        (self.size + 7) & !7
    }

    /// Validates that the object size is sane.
    ///
    /// Returns the size if valid, or an error if the size is invalid.
    /// This should be called when reading an ObjectHeader from a journal file
    /// to protect against corrupted data.
    pub fn validated_size(&self) -> crate::error::Result<u64> {
        let min_size = std::mem::size_of::<ObjectHeader>() as u64;

        if self.size < min_size {
            return Err(crate::error::JournalError::InvalidObjectSize(self.size));
        }

        Ok(self.size)
    }
}

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct FieldObjectHeader {
    pub object_header: ObjectHeader,
    pub hash: u64,
    pub next_hash_offset: Option<NonZeroU64>,
    pub head_data_offset: Option<NonZeroU64>,
}

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct OffsetArrayObjectHeader {
    pub object_header: ObjectHeader,
    pub next_offset_array: Option<NonZeroU64>,
}

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct HashItem {
    pub head_hash_offset: Option<NonZeroU64>,
    pub tail_hash_offset: Option<NonZeroU64>,
}

#[derive(Debug)]
pub struct FieldObject<B: ByteSlice> {
    pub header: Ref<B, FieldObjectHeader>,
    pub payload: B,
}

impl<B: SplitByteSlice> JournalObject<B> for FieldObject<B> {
    const EXPECTED_TYPE: Option<ObjectType> = Some(ObjectType::Field);
    fn from_data(data: B, _is_compact: bool) -> Option<Self> {
        let (header, payload) = zerocopy::Ref::from_prefix(data).ok()?;
        Some(FieldObject { header, payload })
    }
}

impl<B: SplitByteSliceMut> JournalObjectMut<B> for FieldObject<B> {
    fn from_data_mut(data: B, _is_compact: bool) -> Option<Self> {
        let (header, payload) = zerocopy::Ref::from_prefix(data).ok()?;
        Some(FieldObject { header, payload })
    }
}

pub enum OffsetsType<B: ByteSlice> {
    Regular(Ref<B, [Option<NonZeroU64>]>),
    Compact(Ref<B, [Option<NonZeroU32>]>),
}

impl<B: ByteSlice> OffsetsType<B> {
    pub fn get(&self, index: usize) -> Option<NonZeroU64> {
        match self {
            OffsetsType::Regular(offsets) => offsets[index],
            OffsetsType::Compact(offsets) => offsets[index].map(NonZeroU64::from),
        }
    }
}

impl<B: ByteSliceMut> OffsetsType<B> {
    pub fn set(&mut self, index: usize, value: NonZeroU64) {
        match self {
            OffsetsType::Regular(offsets) => offsets[index] = Some(value),
            OffsetsType::Compact(offsets) => {
                assert!(value.get() <= u32::MAX as u64);
                offsets[index] = NonZeroU32::new(value.get() as u32);
            }
        }
    }
}

impl<B: ByteSlice> std::fmt::Debug for OffsetsType<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OffsetsType::Regular(items) => write!(f, "Regular({} items)", items.len()),
            OffsetsType::Compact(items) => write!(f, "Compact({} items)", items.len()),
        }
    }
}

pub struct OffsetArrayObject<B: ByteSlice> {
    pub header: Ref<B, OffsetArrayObjectHeader>,
    pub items: OffsetsType<B>,
}

impl<B: ByteSlice> OffsetArrayObject<B> {
    #[inline(always)]
    pub fn capacity(&self) -> usize {
        match &self.items {
            OffsetsType::Regular(offsets) => offsets.len(),
            OffsetsType::Compact(offsets) => offsets.len(),
        }
    }

    pub fn len(&self, remaining_items: usize) -> usize {
        self.capacity().min(remaining_items)
    }

    pub fn is_empty(&self, remaining_items: usize) -> bool {
        self.len(remaining_items) == 0
    }

    pub fn get(&self, index: usize, remaining_items: usize) -> Result<Option<NonZeroU64>> {
        if self.is_empty(remaining_items) {
            return Err(JournalError::EmptyOffsetArrayNode);
        }
        // The size can have changed since the caller read it: another process owns the file.
        if index >= self.capacity() {
            return Err(JournalError::ObjectExceedsFileBounds);
        }

        Ok(self.items.get(index))
    }

    pub fn collect_offsets(
        &self,
        start_index: usize,
        remaining_items: usize,
        offsets: &mut Vec<NonZeroU64>,
    ) -> Result<()> {
        let len = self.len(remaining_items);

        if start_index >= len {
            return Err(JournalError::InvalidOffsetArrayIndex);
        }

        match &self.items {
            OffsetsType::Regular(s) => {
                for &offset in &s[start_index..len] {
                    offsets.push(offset.ok_or(JournalError::InvalidOffset)?);
                }
            }
            OffsetsType::Compact(s) => {
                for &offset in &s[start_index..len] {
                    offsets.push(NonZeroU64::from(offset.ok_or(JournalError::InvalidOffset)?));
                }
            }
        }

        Ok(())
    }
}

impl<B: ByteSliceMut> OffsetArrayObject<B> {
    pub fn set(&mut self, index: usize, offset: NonZeroU64) -> Result<()> {
        if index >= self.capacity() {
            return Err(JournalError::OutOfBoundsIndex);
        }

        self.items.set(index, offset);
        Ok(())
    }
}

impl<B: ByteSlice> std::fmt::Debug for OffsetArrayObject<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JournalHeader")
            .field("header", &self.header)
            .finish()
    }
}

impl<B: SplitByteSlice> JournalObject<B> for OffsetArrayObject<B> {
    const EXPECTED_TYPE: Option<ObjectType> = Some(ObjectType::EntryArray);
    #[inline(always)]
    fn from_data(data: B, is_compact: bool) -> Option<Self> {
        let (header_data, items_data) = data
            .split_at(std::mem::size_of::<OffsetArrayObjectHeader>())
            .ok()?;

        let header = zerocopy::Ref::from_bytes(header_data).ok()?;

        let items_type = if is_compact {
            let compact_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            OffsetsType::Compact(compact_items)
        } else {
            let regular_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            OffsetsType::Regular(regular_items)
        };

        Some(OffsetArrayObject {
            header,
            items: items_type,
        })
    }
}

impl<B: SplitByteSliceMut> JournalObjectMut<B> for OffsetArrayObject<B> {
    fn from_data_mut(data: B, is_compact: bool) -> Option<Self> {
        let (header_data, items_data) = data
            .split_at(std::mem::size_of::<OffsetArrayObjectHeader>())
            .ok()?;

        let header = zerocopy::Ref::from_bytes(header_data).ok()?;

        let items_type = if is_compact {
            let compact_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            OffsetsType::Compact(compact_items)
        } else {
            let regular_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            OffsetsType::Regular(regular_items)
        };

        Some(OffsetArrayObject {
            header,
            items: items_type,
        })
    }
}

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct EntryObjectHeader {
    pub object_header: ObjectHeader,
    pub seqnum: u64,
    pub realtime: u64,
    pub monotonic: u64,
    pub boot_id: [u8; 16], // UUID/128-bit ID
    pub xor_hash: u64,
}

// For regular (non-compact) format - an array of these follows the header
#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct RegularEntryItem {
    pub object_offset: u64,
    pub hash: u64,
}

// For compact format - an array of these follows the header
#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct CompactEntryItem {
    pub object_offset: u32,
}

pub enum EntryItemsType<B: ByteSlice> {
    Regular(Ref<B, [RegularEntryItem]>),
    Compact(Ref<B, [CompactEntryItem]>),
}

impl<B: ByteSliceMut> EntryItemsType<B> {
    pub fn set(&mut self, index: usize, object_offset: NonZeroU64, hash: Option<u64>) {
        match self {
            EntryItemsType::Regular(entry_items) => {
                entry_items[index].object_offset = object_offset.get();
                entry_items[index].hash = hash.unwrap();
            }
            EntryItemsType::Compact(entry_items) => {
                debug_assert!(hash.is_none());
                assert!(object_offset.get() <= u32::MAX as u64);
                entry_items[index].object_offset = object_offset.get() as u32;
            }
        }
    }
}

impl<B: ByteSlice> EntryItemsType<B> {
    pub fn get(&self, index: usize) -> u64 {
        match self {
            EntryItemsType::Regular(entry_items) => entry_items[index].object_offset,
            EntryItemsType::Compact(entry_items) => entry_items[index].object_offset as u64,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            EntryItemsType::Regular(entry_items) => entry_items.len(),
            EntryItemsType::Compact(entry_items) => entry_items.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            EntryItemsType::Regular(entry_items) => entry_items.is_empty(),
            EntryItemsType::Compact(entry_items) => entry_items.is_empty(),
        }
    }
}

impl<B: ByteSlice> std::fmt::Debug for EntryItemsType<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EntryItemsType::Regular(items) => write!(f, "Regular({} items)", items.len()),
            EntryItemsType::Compact(items) => write!(f, "Compact({} items)", items.len()),
        }
    }
}

pub struct EntryObject<B: ByteSlice> {
    pub header: Ref<B, EntryObjectHeader>,
    pub items: EntryItemsType<B>,
}

impl<B: ByteSlice> EntryObject<B> {
    pub fn collect_offsets(&self, offsets: &mut Vec<NonZeroU64>) -> Result<()> {
        match &self.items {
            EntryItemsType::Regular(items) => {
                offsets.reserve(items.len());

                for item in items.iter() {
                    let offset =
                        NonZeroU64::new(item.object_offset).ok_or(JournalError::InvalidOffset)?;
                    offsets.push(offset);
                }
            }
            EntryItemsType::Compact(items) => {
                offsets.reserve(items.len());

                for item in items.iter() {
                    let offset = NonZeroU64::new(item.object_offset as u64)
                        .ok_or(JournalError::InvalidOffset)?;
                    offsets.push(offset);
                }
            }
        }

        Ok(())
    }
}

impl<B: ByteSlice> std::fmt::Debug for EntryObject<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EntryObject")
            .field("header", &self.header)
            .field("items", &self.items)
            .finish()
    }
}

impl<B: SplitByteSlice> JournalObject<B> for EntryObject<B> {
    const EXPECTED_TYPE: Option<ObjectType> = Some(ObjectType::Entry);
    #[inline(always)]
    fn from_data(data: B, is_compact: bool) -> Option<Self> {
        let (header_data, items_data) = data
            .split_at(std::mem::size_of::<EntryObjectHeader>())
            .ok()?;

        let header = zerocopy::Ref::from_bytes(header_data).ok()?;

        let items_type = if is_compact {
            let compact_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            EntryItemsType::Compact(compact_items)
        } else {
            let regular_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            EntryItemsType::Regular(regular_items)
        };

        Some(EntryObject {
            header,
            items: items_type,
        })
    }
}

impl<B: SplitByteSliceMut> JournalObjectMut<B> for EntryObject<B> {
    fn from_data_mut(data: B, is_compact: bool) -> Option<Self> {
        let (header_data, items_data) = data
            .split_at(std::mem::size_of::<EntryObjectHeader>())
            .ok()?;

        let header = zerocopy::Ref::from_bytes(header_data).ok()?;

        let items_type = if is_compact {
            let compact_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            EntryItemsType::Compact(compact_items)
        } else {
            let regular_items = zerocopy::Ref::from_bytes(items_data).ok()?;
            EntryItemsType::Regular(regular_items)
        };

        Some(EntryObject {
            header,
            items: items_type,
        })
    }
}

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct DataObjectHeader {
    pub object_header: ObjectHeader,
    pub hash: u64,
    pub next_hash_offset: Option<NonZeroU64>,
    pub next_field_offset: Option<NonZeroU64>,
    pub entry_offset: Option<NonZeroU64>,
    pub entry_array_offset: Option<NonZeroU64>,
    pub n_entries: Option<NonZeroU64>,
}

impl DataObjectHeader {
    pub fn xz_compressed(&self) -> bool {
        self.object_header.xz_compressed()
    }

    pub fn lz4_compressed(&self) -> bool {
        self.object_header.lz4_compressed()
    }

    pub fn zstd_compressed(&self) -> bool {
        self.object_header.zstd_compressed()
    }

    pub fn is_compressed(&self) -> bool {
        self.object_header.is_compressed()
    }

    pub fn inlined_cursor(&self) -> Option<InlinedCursor> {
        let inlined_offset = self.entry_offset?;
        let cursor = match self.n_entries?.get() {
            1 => None,
            n => {
                let total_items = NonZeroUsize::new(n as usize - 1)?;
                Some(Cursor::at_head(List::new(
                    self.entry_array_offset?,
                    total_items,
                )))
            }
        };
        Some(InlinedCursor::new(inlined_offset, cursor))
    }
}

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, PartialEq, Eq)]
#[repr(C)]
pub struct CompactDataFields {
    pub tail_entry_array_offset: u32,
    pub tail_entry_array_n_entries: u32,
}

#[derive(PartialEq, Eq)]
pub enum DataPayloadType<B: ByteSlice> {
    Regular(B),
    Compact {
        compact_fields: Ref<B, CompactDataFields>,
        payload: B,
    },
}

impl<B: ByteSlice> std::fmt::Debug for DataPayloadType<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataPayloadType::Regular(payload) => write!(f, "Regular({} bytes)", payload.len()),
            DataPayloadType::Compact {
                compact_fields,
                payload,
            } => write!(
                f,
                "Compact(fields: {:?}, payload: {} bytes)",
                compact_fields,
                payload.len()
            ),
        }
    }
}

// Complete Data Object structure
pub struct DataObject<B: ByteSlice> {
    pub header: Ref<B, DataObjectHeader>,
    pub payload: DataPayloadType<B>,
}

impl<B: ByteSlice> std::fmt::Debug for DataObject<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataObject")
            .field("header", &self.header)
            .field("payload", &self.payload)
            .finish()
    }
}

impl<B: SplitByteSlice> JournalObject<B> for DataObject<B> {
    const EXPECTED_TYPE: Option<ObjectType> = Some(ObjectType::Data);
    #[inline(always)]
    fn from_data(data: B, is_compact: bool) -> Option<Self> {
        let (header_data, remaining_data) = data
            .split_at(std::mem::size_of::<DataObjectHeader>())
            .ok()?;

        let header = zerocopy::Ref::from_bytes(header_data).ok()?;

        let payload = if is_compact {
            let (fields_data, payload_data) = remaining_data
                .split_at(std::mem::size_of::<CompactDataFields>())
                .ok()?;

            let compact_fields = zerocopy::Ref::from_bytes(fields_data).ok()?;

            DataPayloadType::Compact {
                compact_fields,
                payload: payload_data,
            }
        } else {
            DataPayloadType::Regular(remaining_data)
        };

        Some(DataObject { header, payload })
    }
}

impl<B: SplitByteSliceMut> JournalObjectMut<B> for DataObject<B> {
    fn from_data_mut(data: B, is_compact: bool) -> Option<Self> {
        let (header_data, remaining_data) = data
            .split_at(std::mem::size_of::<DataObjectHeader>())
            .ok()?;

        let header = zerocopy::Ref::from_bytes(header_data).ok()?;

        let payload = if is_compact {
            let (fields_data, payload_data) = remaining_data
                .split_at(std::mem::size_of::<CompactDataFields>())
                .ok()?;

            let compact_fields = zerocopy::Ref::from_bytes(fields_data).ok()?;

            DataPayloadType::Compact {
                compact_fields,
                payload: payload_data,
            }
        } else {
            DataPayloadType::Regular(remaining_data)
        };

        Some(DataObject { header, payload })
    }
}

impl<B: ByteSlice> DataObject<B> {
    #[doc(hidden)]
    pub fn tail_entry_array_hint(&self) -> Option<(u32, u32)> {
        match &self.payload {
            DataPayloadType::Compact { compact_fields, .. } => Some((
                compact_fields.tail_entry_array_offset,
                compact_fields.tail_entry_array_n_entries,
            )),
            DataPayloadType::Regular(_) => None,
        }
    }

    pub fn raw_payload(&self) -> &[u8] {
        match &self.payload {
            DataPayloadType::Regular(payload) => payload,
            DataPayloadType::Compact { payload, .. } => payload,
        }
    }

    pub fn inlined_cursor(&self) -> Option<InlinedCursor> {
        self.header.inlined_cursor()
    }

    pub fn is_compressed(&self) -> bool {
        self.header.is_compressed()
    }

    pub fn xz_compressed(&self) -> bool {
        self.header.xz_compressed()
    }

    pub fn lz4_compressed(&self) -> bool {
        self.header.lz4_compressed()
    }

    pub fn zstd_compressed(&self) -> bool {
        self.header.zstd_compressed()
    }

    pub fn decompress(&self, buf: &mut Vec<u8>) -> Result<usize> {
        debug_assert!(self.is_compressed());

        if self.zstd_compressed() {
            decompress_zstd_payload(self.raw_payload(), buf)
        } else if self.lz4_compressed() {
            decompress_lz4_payload(self.raw_payload(), buf)
        } else if self.xz_compressed() {
            decompress_xz_payload(self.raw_payload(), buf)
        } else {
            clear_compression_error(buf, JournalError::UnknownCompressionMethod)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::object_compression::{
        MAX_UNCOMPRESSED_DATA_OBJECT_SIZE, read_limited_to_end_with_cap,
    };
    use std::io::Read;

    fn data_object_bytes(payload: &[u8], flags: u8) -> Vec<u8> {
        let header = DataObjectHeader {
            object_header: ObjectHeader {
                type_: ObjectType::Data as u8,
                flags,
                reserved: [0; 6],
                size: (std::mem::size_of::<DataObjectHeader>() + payload.len()) as u64,
            },
            hash: 0,
            next_hash_offset: None,
            next_field_offset: None,
            entry_offset: None,
            entry_array_offset: None,
            n_entries: None,
        };

        let mut bytes = Vec::with_capacity(header.object_header.size as usize);
        bytes.extend_from_slice(header.as_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    #[test]
    fn lz4_decompress_clears_buffer_on_short_prefix() {
        let bytes = data_object_bytes(b"short", ObjectFlags::CompressedLz4 as u8);
        let object = DataObject::from_data(bytes.as_slice(), false).unwrap();
        let mut buf = b"stale".to_vec();

        assert!(matches!(
            object.decompress(&mut buf),
            Err(JournalError::DecompressorError)
        ));
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), 0);
    }

    #[test]
    fn lz4_decompress_rejects_oversized_payload_prefix() {
        let mut stored_payload = Vec::new();
        stored_payload
            .extend_from_slice(&((MAX_UNCOMPRESSED_DATA_OBJECT_SIZE as u64) + 1).to_le_bytes());
        stored_payload.extend_from_slice(b"invalid");

        let bytes = data_object_bytes(&stored_payload, ObjectFlags::CompressedLz4 as u8);
        let object = DataObject::from_data(bytes.as_slice(), false).unwrap();
        let mut buf = b"stale".to_vec();

        assert!(matches!(
            object.decompress(&mut buf),
            Err(JournalError::DecompressorError)
        ));
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), 0);
    }

    #[test]
    fn lz4_decompress_clears_buffer_on_decode_error() {
        let uncompressed_size = 4usize;
        let mut stored_payload = Vec::new();
        stored_payload.extend_from_slice(&(uncompressed_size as u64).to_le_bytes());
        stored_payload.extend_from_slice(&[0x10, b'a', 1, 0]);

        let bytes = data_object_bytes(&stored_payload, ObjectFlags::CompressedLz4 as u8);
        let object = DataObject::from_data(bytes.as_slice(), false).unwrap();
        let mut buf = b"stale".to_vec();

        assert!(matches!(
            object.decompress(&mut buf),
            Err(JournalError::DecompressorError)
        ));
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), 0);
    }

    #[test]
    fn lz4_decompress_rejects_size_mismatch() {
        let uncompressed_size = 4usize;
        let mut stored_payload = Vec::new();
        stored_payload.extend_from_slice(&(uncompressed_size as u64).to_le_bytes());
        stored_payload.extend_from_slice(&[0x30, b'a', b'b', b'c']);

        let bytes = data_object_bytes(&stored_payload, ObjectFlags::CompressedLz4 as u8);
        let object = DataObject::from_data(bytes.as_slice(), false).unwrap();
        let mut buf = b"stale".to_vec();

        assert!(matches!(
            object.decompress(&mut buf),
            Err(JournalError::DecompressorError)
        ));
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), 0);
    }

    #[test]
    fn read_limited_to_end_errors_and_clears_when_limit_is_exceeded() {
        let mut buf = b"stale".to_vec();

        assert!(matches!(
            read_limited_to_end_with_cap(std::io::repeat(b'x').take(5), &mut buf, 4),
            Err(JournalError::DecompressorError)
        ));
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), 0);
    }
}

// SHA-256 HMAC is 32 bytes (256 bits)
pub const TAG_LENGTH: usize = 256 / 8;

#[derive(Debug, Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct TagObjectHeader {
    pub object_header: ObjectHeader,
    pub seqnum: u64,
    pub epoch: u64,
    pub tag: [u8; TAG_LENGTH], // SHA-256 HMAC
}

pub struct TagObject<B: ByteSlice> {
    pub header: Ref<B, TagObjectHeader>,
}

impl<B: ByteSlice> std::fmt::Debug for TagObject<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TagObject")
            .field("header", &self.header)
            .finish()
    }
}

impl<B: SplitByteSlice> JournalObject<B> for TagObject<B> {
    const EXPECTED_TYPE: Option<ObjectType> = Some(ObjectType::Tag);
    fn from_data(data: B, _is_compact: bool) -> Option<Self> {
        let header = zerocopy::Ref::from_bytes(data).ok()?;
        Some(TagObject { header })
    }
}

impl<B: SplitByteSliceMut> JournalObjectMut<B> for TagObject<B> {
    fn from_data_mut(data: B, _is_compact: bool) -> Option<Self> {
        let header = zerocopy::Ref::from_bytes(data).ok()?;
        Some(TagObject { header })
    }
}

impl<B: ByteSlice> TagObject<B> {
    // Helper function to format tag as hex string
    pub fn tag_as_hex(&self) -> String {
        self.header
            .tag
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect()
    }
}
