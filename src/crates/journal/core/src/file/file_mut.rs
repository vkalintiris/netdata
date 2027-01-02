use super::file::{
    Compression, JOURNAL_COMPACT_SIZE_MAX, JournalFile, JournalFileOptions, OBJECT_ALIGNMENT,
    map_hash_table, round_up_to_file_size_increment, validate_offset_alignment,
};
use super::mmap::{MemoryMap, MemoryMapMut, WindowManager, read_file_exact_at};
use super::object::*;
use super::reserve::reserve_file_space;
use crate::error::{JournalError, Result};
use crate::file::guarded_cell::GuardedCell;
use crate::file::value_guard::ValueGuard;
use std::fs::{File, OpenOptions};
use std::num::NonZeroU64;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use zerocopy::FromBytes;

#[derive(Debug, Clone, Copy)]
struct CreateLayout {
    data_hash_table_size: u64,
    field_hash_table_size: u64,
    data_hash_table_offset: u64,
    field_hash_table_offset: u64,
    data_hash_table_object_offset: u64,
    file_size: u64,
}

#[derive(Debug, Clone, Copy)]
struct MutableObjectContext {
    object_type: ObjectType,
    is_compact: bool,
    arena_end: u64,
}

/// Every refusal decidable from the header alone, before any mutation.
fn validate_writable_header(
    header: &JournalHeader,
    file_size: u64,
    archive_only: bool,
) -> Result<()> {
    if header.signature != *b"LPKSHHRH" {
        return Err(JournalError::InvalidMagicNumber);
    }
    header.validate_open_state()?;
    if header.header_size < std::mem::size_of::<JournalHeader>() as u64 {
        return Err(JournalError::UnsupportedJournalFile);
    }
    if !header.has_incompatible_flag(HeaderIncompatibleFlags::KeyedHash)
        || header.incompatible_flags & !SUPPORTED_INCOMPATIBLE_FLAGS != 0
    {
        return Err(JournalError::UnsupportedJournalFile);
    }
    // Appends index every object, so both tables must exist before mutation.
    if header.data_hash_table_offset.is_none()
        || header.field_hash_table_offset.is_none()
        || header.tail_object_offset.is_none()
    {
        return Err(JournalError::InvalidObjectLocation);
    }
    if !archive_only {
        validate_entry_append_target(header, file_size)?;
    } else if header.has_incompatible_flag(HeaderIncompatibleFlags::Compact)
        && file_size > JOURNAL_COMPACT_SIZE_MAX
    {
        return Err(JournalError::ObjectExceedsFileBounds);
    }
    header.validate_empty_entry_metadata()
}

/// The refusals that apply only when entries will be appended. systemd's
/// writer refuses these files too (journal-file.c journal_file_verify_header),
/// then sets the file aside and continues the sequence in a new one;
/// `UnsupportedJournalFile` lets `Log` do the same. Archive-only opens skip
/// them, so earlier releases' files stay retainable.
fn validate_entry_append_target(header: &JournalHeader, file_size: u64) -> Result<()> {
    const KNOWN_COMPATIBLE: u32 = HeaderCompatibleFlags::Sealed as u32
        | HeaderCompatibleFlags::TailEntryBootId as u32
        | HeaderCompatibleFlags::SealedContinuous as u32;
    if header.header_size != std::mem::size_of::<JournalHeader>() as u64
        || header.compatible_flags & !KNOWN_COMPATIBLE != 0
        || !header.has_compatible_flag(HeaderCompatibleFlags::TailEntryBootId)
        || header.state == JournalState::Archived as u8
    {
        return Err(JournalError::UnsupportedJournalFile);
    }
    // Continuing a sealed file needs its sealing state, which this writer
    // cannot restore; systemd also refuses it without the key. Appending
    // unsealed would leave a tail that is not tamper-evident.
    if header.has_compatible_flag(HeaderCompatibleFlags::Sealed) {
        return Err(JournalError::UnsupportedJournalFile);
    }
    // Earlier releases accepted any caller timestamp; appending after such a
    // tail would produce entries systemd refuses.
    if (header.n_entries != 0 || header.tail_entry_offset != 0)
        && (header.tail_entry_boot_id == [0; 16]
            || !valid_realtime(header.head_entry_realtime)
            || !valid_realtime(header.tail_entry_realtime)
            || !valid_monotonic(header.tail_entry_monotonic))
    {
        return Err(JournalError::UnsupportedJournalFile);
    }
    // Offsets past 4 GiB fit neither compact items nor the 32-bit tail entry
    // array hint. Earlier releases could grow regular files past it.
    if file_size > JOURNAL_COMPACT_SIZE_MAX {
        return Err(JournalError::UnsupportedJournalFile);
    }
    Ok(())
}

impl JournalFile<super::mmap::MmapMut> {
    /// Opens an existing file to append entries. Reservation errors preserve
    /// the bytes and length, though timestamps and allocation may change.
    pub fn open_for_append(file: &crate::repository::File, window_size: u64) -> Result<Self> {
        Self::open_writable(file, window_size, false)
    }

    /// Opens an existing file only to close or archive it, never to append.
    /// That rewrites only the header, which has storage, so it also works on a
    /// full disk.
    #[doc(hidden)]
    pub fn open_for_archive(file: &crate::repository::File, window_size: u64) -> Result<Self> {
        Self::open_writable(file, window_size, true)
    }

    fn open_writable(
        file: &crate::repository::File,
        window_size: u64,
        archive_only: bool,
    ) -> Result<Self> {
        debug_assert_eq!(window_size % OBJECT_ALIGNMENT, 0);

        let fd = OpenOptions::new()
            .read(true)
            .write(true)
            .open(file.as_path())?;

        let header_size = std::mem::size_of::<JournalHeader>() as u64;
        let file_size = fd.metadata()?.len();
        if file_size < header_size {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        let mut header_bytes = [0u8; std::mem::size_of::<JournalHeader>()];
        read_file_exact_at(&fd, 0, &mut header_bytes)?;
        let header = JournalHeader::read_from_prefix(&header_bytes).unwrap().0;
        validate_writable_header(&header, file_size, archive_only)?;
        Self::validate_committed_arena_header(&header, file_size, |offset, bytes| {
            read_file_exact_at(&fd, offset, bytes)
        })?;
        if !archive_only {
            reserve_file_space(&fd, 0, file_size)?;
        }
        let header_map = super::mmap::MmapMut::create_checked(&fd, 0, header_size, file_size)?;

        let data_hash_table_map = map_hash_table(
            &fd,
            header.header_size,
            header.data_hash_table_offset,
            header.data_hash_table_size,
        )?;
        let field_hash_table_map = map_hash_table(
            &fd,
            header.header_size,
            header.field_hash_table_offset,
            header.field_hash_table_size,
        )?;

        let window_manager =
            GuardedCell::new(WindowManager::new_writer_owned(fd, window_size, 32)?);

        let journal = JournalFile {
            recovery_enabled: false,
            recovery: Default::default(),
            recovery_changed: std::cell::Cell::new(false),
            filter_recovery_seen: std::cell::Cell::new(false),
            array_damage: Default::default(),
            file: file.clone(),
            header_map,
            sanitized_header: None,
            data_hash_table_map,
            field_hash_table_map,
            window_manager,
            seal_options: None,
        };
        Ok(journal)
    }
}

impl<M: MemoryMapMut> JournalFile<M> {
    /// Syncs all file data to disk, ensuring all changes are persisted
    ///
    /// This performs a two-step sync process:
    /// 1. Flushes memory-mapped regions to the file page cache (msync)
    /// 2. Syncs the file page cache to physical disk (fdatasync)
    pub fn sync(&mut self) -> Result<()> {
        // Flush memory-mapped header to file page cache
        self.header_map.flush()?;

        // Sync file page cache to disk
        let (logical_size, header_size) = {
            let header = self.journal_header_ref();
            (header.header_size + header.arena_size, header.header_size)
        };
        let header_bytes = self.header_map[..header_size as usize].to_vec();
        let window_manager = self.window_manager.get_mut();
        window_manager.sync(logical_size, &header_bytes)?;

        Ok(())
    }

    /// Extends the file to `size` bytes that all have storage. On failure
    /// nothing changes.
    pub(super) fn grow_file(&mut self, size: u64) -> Result<()> {
        self.window_manager.get_mut().grow(size)
    }

    /// Returns the storage from `offset` to the end of the file to the file
    /// system. The file size does not change.
    pub(super) fn release_space_from(&mut self, offset: u64) {
        self.window_manager.get_mut().release_from(offset);
    }

    /// Trigger a stock-reader-visible post-change notification after mmap append.
    pub fn post_change(&mut self) -> Result<()> {
        let logical_size = {
            let header = self.journal_header_ref();
            header.header_size + header.arena_size
        };
        self.window_manager.get_mut().post_change(logical_size)
    }

    /// Creates a successor journal file with optimized bucket sizes based on this file's utilization
    pub fn create_successor(
        &self,
        file: &crate::repository::File,
        max_file_size: Option<u64>,
    ) -> Result<Self> {
        self.create_successor_with_file_mode(file, max_file_size, self.current_file_mode())
    }

    pub fn create_successor_with_file_mode(
        &self,
        file: &crate::repository::File,
        max_file_size: Option<u64>,
        file_mode: u32,
    ) -> Result<Self> {
        Self::create(file, self.successor_options(max_file_size, file_mode))
    }

    /// The options `create_successor` uses, for callers that close this file
    /// before they create the next one.
    #[doc(hidden)]
    pub fn successor_options(
        &self,
        max_file_size: Option<u64>,
        file_mode: u32,
    ) -> JournalFileOptions {
        let header = self.journal_header_ref();
        let bucket_utilization = self.bucket_utilization();

        let options = JournalFileOptions::new(
            uuid::Uuid::from_bytes(header.machine_id),
            uuid::Uuid::from_bytes(header.tail_entry_boot_id),
            uuid::Uuid::from_bytes(header.seqnum_id),
        )
        .with_window_size(8 * 1024 * 1024)
        .with_keyed_hash(header.has_incompatible_flag(HeaderIncompatibleFlags::KeyedHash))
        .with_compact(header.has_incompatible_flag(HeaderIncompatibleFlags::Compact))
        .with_file_mode(file_mode)
        .with_optimized_buckets(bucket_utilization, max_file_size);

        if header.has_incompatible_flag(HeaderIncompatibleFlags::CompressedZstd) {
            options.with_compression(Compression::Zstd)
        } else if header.has_incompatible_flag(HeaderIncompatibleFlags::CompressedXz) {
            options.with_compression(Compression::Xz)
        } else if header.has_incompatible_flag(HeaderIncompatibleFlags::CompressedLz4) {
            options.with_compression(Compression::Lz4)
        } else {
            options
        }
    }

    /// Creates a journal file and reserves its space. When the disk is full, or
    /// the file cannot be initialized for another reason, this removes the file
    /// and returns the cause.
    pub fn create(file: &crate::repository::File, options: JournalFileOptions) -> Result<Self> {
        // Refuse before opening, which creates or truncates the target.
        let layout = Self::create_layout(&options)?;
        if layout.file_size > JOURNAL_COMPACT_SIZE_MAX {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        let fd = Self::open_new_file(file, options.file_mode)?;
        // The mappings of a failed attempt are gone when this returns, which
        // Windows needs to delete the file.
        let result = Self::initialize_new_file(fd, file, options, layout);
        if result.is_err() {
            let _ = std::fs::remove_file(file.as_path());
        }
        result
    }

    fn initialize_new_file(
        fd: File,
        file: &crate::repository::File,
        options: JournalFileOptions,
        layout: CreateLayout,
    ) -> Result<Self> {
        reserve_file_space(&fd, 0, layout.file_size)?;
        let mut header = Self::create_header(&options, layout);
        let data_hash_table_map = map_hash_table(
            &fd,
            header.header_size,
            header.data_hash_table_offset,
            header.data_hash_table_size,
        )?;
        let field_hash_table_map = map_hash_table(
            &fd,
            header.header_size,
            header.field_hash_table_offset,
            header.field_hash_table_size,
        )?;
        let header_map = Self::create_header_map(&fd, &mut header)?;
        let window_manager = GuardedCell::new(WindowManager::new_writer_owned_with_strategy(
            fd,
            options.window_size,
            32,
            options.experimental_mmap_strategy,
        )?);

        let mut jf = JournalFile {
            recovery_enabled: false,
            recovery: Default::default(),
            recovery_changed: std::cell::Cell::new(false),
            filter_recovery_seen: std::cell::Cell::new(false),
            array_damage: Default::default(),
            file: file.clone(),
            header_map,
            sanitized_header: None,
            data_hash_table_map,
            field_hash_table_map,
            window_manager,
            seal_options: options.seal.clone(),
        };

        jf.write_initial_hash_table_headers(header)?;
        jf.sync()?;
        Ok(jf)
    }

    fn current_file_mode(&self) -> u32 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(metadata) = std::fs::metadata(self.file.as_path()) {
                return metadata.permissions().mode() & 0o777;
            }
        }
        super::file::DEFAULT_JOURNAL_FILE_MODE
    }

    fn open_new_file(file: &crate::repository::File, mode: u32) -> Result<File> {
        let mut open_options = OpenOptions::new();
        open_options
            .create(true)
            .truncate(true)
            .read(true)
            .write(true);
        #[cfg(unix)]
        open_options.mode(mode);
        Ok(open_options.open(file.as_path())?)
    }

    fn create_layout(options: &JournalFileOptions) -> Result<CreateLayout> {
        let data_hash_table_size =
            options.data_hash_table_buckets as u64 * std::mem::size_of::<HashItem>() as u64;
        let field_hash_table_size =
            options.field_hash_table_buckets as u64 * std::mem::size_of::<HashItem>() as u64;
        let field_hash_table_offset = std::mem::size_of::<JournalHeader>() as u64
            + std::mem::size_of::<ObjectHeader>() as u64;
        let data_hash_table_offset = field_hash_table_offset
            + field_hash_table_size
            + std::mem::size_of::<ObjectHeader>() as u64;
        let data_hash_table_object_offset =
            data_hash_table_offset - std::mem::size_of::<ObjectHeader>() as u64;
        let append_offset = data_hash_table_offset + data_hash_table_size;
        let file_size = round_up_to_file_size_increment(append_offset)?;
        Ok(CreateLayout {
            data_hash_table_size,
            field_hash_table_size,
            data_hash_table_offset,
            field_hash_table_offset,
            data_hash_table_object_offset,
            file_size,
        })
    }

    fn create_header(options: &JournalFileOptions, layout: CreateLayout) -> JournalHeader {
        let mut compatible_flags = HeaderCompatibleFlags::TailEntryBootId as u32;
        let mut incompatible_flags = options.compression.as_incompatible_flag();
        if options.enable_keyed_hash {
            incompatible_flags |= HeaderIncompatibleFlags::KeyedHash as u32;
        }
        if options.compact {
            incompatible_flags |= HeaderIncompatibleFlags::Compact as u32;
        }
        if options.seal.is_some() {
            compatible_flags |= HeaderCompatibleFlags::Sealed as u32;
            compatible_flags |= HeaderCompatibleFlags::SealedContinuous as u32;
        }
        let header_size = std::mem::size_of::<JournalHeader>() as u64;
        JournalHeader {
            signature: *b"LPKSHHRH",
            compatible_flags,
            incompatible_flags,
            data_hash_table_offset: NonZeroU64::new(layout.data_hash_table_offset),
            data_hash_table_size: NonZeroU64::new(layout.data_hash_table_size),
            field_hash_table_offset: NonZeroU64::new(layout.field_hash_table_offset),
            field_hash_table_size: NonZeroU64::new(layout.field_hash_table_size),
            tail_object_offset: NonZeroU64::new(layout.data_hash_table_object_offset),
            header_size,
            n_objects: 2,
            arena_size: layout.file_size - header_size,
            machine_id: *options.machine_id.as_bytes(),
            file_id: *options.file_id.as_bytes(),
            seqnum_id: *options.seqnum_id.as_bytes(),
            ..JournalHeader::default()
        }
    }

    fn create_header_map(fd: &File, header: &mut JournalHeader) -> Result<M> {
        let header_size = std::mem::size_of::<JournalHeader>() as u64;
        let mut header_map = M::create(fd, 0, header_size)?;
        {
            let header_mut = JournalHeader::mut_from_prefix(&mut header_map).unwrap().0;
            *header_mut = *header;
            header_mut.state = JournalState::Online as u8;
            header.state = JournalState::Online as u8;
        }
        Ok(header_map)
    }

    fn write_initial_hash_table_headers(&mut self, header: JournalHeader) -> Result<()> {
        self.write_hash_table_object_header(
            header.data_hash_table_offset.unwrap(),
            header.data_hash_table_size.unwrap(),
            ObjectType::DataHashTable,
        )?;
        self.write_hash_table_object_header(
            header.field_hash_table_offset.unwrap(),
            header.field_hash_table_size.unwrap(),
            ObjectType::FieldHashTable,
        )
    }

    fn write_hash_table_object_header(
        &self,
        table_offset: NonZeroU64,
        table_size: NonZeroU64,
        object_type: ObjectType,
    ) -> Result<()> {
        let object_offset =
            NonZeroU64::new(table_offset.get() - std::mem::size_of::<ObjectHeader>() as u64)
                .unwrap();
        let object_header = self.object_header_mut(object_offset)?;
        object_header.type_ = object_type as u8;
        object_header.size = table_size.get() + std::mem::size_of::<ObjectHeader>() as u64;
        Ok(())
    }

    pub fn journal_header_mut(&mut self) -> &mut JournalHeader {
        JournalHeader::mut_from_prefix(&mut self.header_map)
            .unwrap()
            .0
    }

    pub fn data_hash_table_mut(&mut self) -> Option<DataHashTable<&mut [u8]>> {
        self.data_hash_table_map
            .as_mut()
            .and_then(|m| DataHashTable::<&mut [u8]>::from_data_mut(m, false))
    }

    pub fn field_hash_table_mut(&mut self) -> Option<FieldHashTable<&mut [u8]>> {
        self.field_hash_table_map
            .as_mut()
            .and_then(|m| FieldHashTable::<&mut [u8]>::from_data_mut(m, false))
    }

    #[allow(clippy::mut_from_ref)]
    fn object_header_mut(&self, offset: NonZeroU64) -> Result<&mut ObjectHeader> {
        validate_offset_alignment(offset)?;
        let size_needed = std::mem::size_of::<ObjectHeader>() as u64;
        let window_manager = self.window_manager.borrow_mut_checked()?;
        let header_slice = window_manager.get_slice_mut(offset.get(), size_needed)?;
        ObjectHeader::mut_from_bytes(header_slice).map_err(|_| JournalError::ZerocopyFailure)
    }

    fn journal_object_mut<'a, T>(
        &'a self,
        type_: ObjectType,
        offset: NonZeroU64,
        size: Option<u64>,
    ) -> Result<ValueGuard<'a, T>>
    where
        T: JournalObjectMut<&'a mut [u8]>,
    {
        let context = self.mutable_object_context(type_, offset)?;
        self.window_manager.with_guarded(offset, |wm| {
            let size_needed = Self::mutable_object_size(wm, context, offset, size)?;
            let data = wm.get_slice_mut(offset.get(), size_needed)?;
            let value =
                T::from_data_mut(data, context.is_compact).ok_or(JournalError::ZerocopyFailure)?;
            Ok(value)
        })
    }

    fn mutable_object_context(
        &self,
        object_type: ObjectType,
        offset: NonZeroU64,
    ) -> Result<MutableObjectContext> {
        validate_offset_alignment(offset)?;
        let journal_header = self.journal_header_ref();
        let header_size = journal_header.header_size;
        if offset.get() < header_size {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        Ok(MutableObjectContext {
            object_type,
            is_compact: journal_header.has_incompatible_flag(HeaderIncompatibleFlags::Compact),
            arena_end: header_size + journal_header.arena_size,
        })
    }

    fn mutable_object_size(
        wm: &mut WindowManager<M>,
        context: MutableObjectContext,
        offset: NonZeroU64,
        size: Option<u64>,
    ) -> Result<u64> {
        match size {
            Some(size) => Self::initialize_mutable_object_header(wm, context, offset, size),
            None => Self::existing_mutable_object_size(wm, context, offset),
        }
    }

    fn initialize_mutable_object_header(
        wm: &mut WindowManager<M>,
        context: MutableObjectContext,
        offset: NonZeroU64,
        size: u64,
    ) -> Result<u64> {
        let header_slice =
            wm.get_slice_mut(offset.get(), std::mem::size_of::<ObjectHeader>() as u64)?;
        let header = ObjectHeader::mut_from_bytes(header_slice)
            .map_err(|_| JournalError::ZerocopyFailure)?;
        header.type_ = context.object_type as u8;
        header.size = size;
        Ok(size)
    }

    fn existing_mutable_object_size(
        wm: &mut WindowManager<M>,
        context: MutableObjectContext,
        offset: NonZeroU64,
    ) -> Result<u64> {
        let header_slice =
            wm.get_slice(offset.get(), std::mem::size_of::<ObjectHeader>() as u64)?;
        let header = ObjectHeader::ref_from_bytes(header_slice)
            .map_err(|_| JournalError::ZerocopyFailure)?;
        if header.type_ != context.object_type as u8 {
            return Err(JournalError::InvalidObjectType);
        }
        let size_needed = header.validated_size()?;
        Self::validate_mutable_object_bounds(context, offset, size_needed)?;
        Ok(size_needed)
    }

    fn validate_mutable_object_bounds(
        context: MutableObjectContext,
        offset: NonZeroU64,
        size_needed: u64,
    ) -> Result<()> {
        let end_offset = offset
            .get()
            .checked_add(size_needed)
            .ok_or(JournalError::ObjectExceedsFileBounds)?;
        if end_offset > context.arena_end {
            return Err(JournalError::ObjectExceedsFileBounds);
        }
        Ok(())
    }

    pub fn offset_array_mut(
        &self,
        offset: NonZeroU64,
        capacity: Option<NonZeroU64>,
    ) -> Result<ValueGuard<'_, OffsetArrayObject<&mut [u8]>>> {
        let size = capacity.map(|c| {
            let mut size = std::mem::size_of::<OffsetArrayObjectHeader>() as u64;

            let is_compact = self
                .journal_header_ref()
                .has_incompatible_flag(HeaderIncompatibleFlags::Compact);
            if is_compact {
                size += c.get() * std::mem::size_of::<u32>() as u64;
            } else {
                size += c.get() * std::mem::size_of::<u64>() as u64;
            }

            size
        });

        self.journal_object_mut(ObjectType::EntryArray, offset, size)
    }

    pub fn field_mut(
        &self,
        offset: NonZeroU64,
        size: Option<u64>,
    ) -> Result<ValueGuard<'_, FieldObject<&mut [u8]>>> {
        let size = size.map(|n| std::mem::size_of::<FieldObjectHeader>() as u64 + n);
        self.journal_object_mut(ObjectType::Field, offset, size)
    }

    pub fn entry_mut(
        &self,
        offset: NonZeroU64,
        size: Option<u64>,
    ) -> Result<ValueGuard<'_, EntryObject<&mut [u8]>>> {
        let size = size.map(|n| std::mem::size_of::<EntryObjectHeader>() as u64 + n);
        self.journal_object_mut(ObjectType::Entry, offset, size)
    }

    pub fn data_mut(
        &self,
        offset: NonZeroU64,
        size: Option<u64>,
    ) -> Result<ValueGuard<'_, DataObject<&mut [u8]>>> {
        let size = size.map(|n| {
            let mut size = std::mem::size_of::<DataObjectHeader>() as u64 + n;
            if self
                .journal_header_ref()
                .has_incompatible_flag(HeaderIncompatibleFlags::Compact)
            {
                size += std::mem::size_of::<CompactDataFields>() as u64;
            }
            size
        });
        self.journal_object_mut(ObjectType::Data, offset, size)
    }

    pub fn tag_mut(
        &self,
        offset: NonZeroU64,
        new: bool,
    ) -> Result<ValueGuard<'_, TagObject<&mut [u8]>>> {
        let size = if new {
            Some(std::mem::size_of::<TagObjectHeader>() as u64)
        } else {
            None
        };
        self.journal_object_mut(ObjectType::Tag, offset, size)
    }
}

macro_rules! impl_hash_table_set_tail_offset {
    (
        $method_name:ident,
        $hash_table_ref:ident,
        $hash_table_mut:ident,
        $object_mut:ident
    ) => {
        pub fn $method_name(&mut self, hash: u64, object_offset: NonZeroU64) -> Result<()> {
            let hash_item = {
                let Some(ht) = self.$hash_table_ref() else {
                    return Err(JournalError::MissingHashTable);
                };
                *ht.hash_item_ref(hash)
            };

            if let Some(tail_hash_offset) = hash_item.tail_hash_offset {
                let mut tail_object = self.$object_mut(tail_hash_offset, None)?;
                tail_object.set_next_hash_offset(object_offset);
            }

            let Some(mut ht) = self.$hash_table_mut() else {
                return Err(JournalError::MissingHashTable);
            };

            let hash_item = ht.hash_item_mut(hash);
            if hash_item.head_hash_offset.is_none() {
                hash_item.head_hash_offset = Some(object_offset);
            }
            hash_item.tail_hash_offset = Some(object_offset);

            Ok(())
        }
    };
}

impl<M: MemoryMapMut> JournalFile<M> {
    impl_hash_table_set_tail_offset!(
        data_hash_table_set_tail_offset,
        data_hash_table_ref,
        data_hash_table_mut,
        data_mut
    );

    impl_hash_table_set_tail_offset!(
        field_hash_table_set_tail_offset,
        field_hash_table_ref,
        field_hash_table_mut,
        field_mut
    );
}
