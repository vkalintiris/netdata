mod root_retention;
pub use root_retention::{
    RootRetentionFile, RootRetentionInventory, RootRetentionResult, inspect_root_retention,
};
mod chain;
use chain::OwnedChain;

mod config;
pub use config::{Config, LogIdentityMode, LogOpenMode, RetentionPolicy, RotationPolicy};

mod boot;
mod helpers;
mod startup;
use helpers::*;
use startup::{ActiveFile, RotationState, build_startup_state};

use crate::{Result, WriterError};
use itoa::Buffer as ItoaBuffer;
pub use journal_common::EntryTimestamps;
use journal_common::{Microseconds, RealtimeClock};
use journal_core::error::JournalError;
use journal_core::file::mmap::MmapMut;
use journal_core::file::{
    EntryField, EntryWriteOptions, FieldNamePolicy, JournalFile, JournalFileOptions, JournalWriter,
    StructuredField,
};
use journal_registry::repository;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

const STACK_ENTRY_REF_LIMIT: usize = 128;
const SOURCE_REALTIME_PREFIX: &[u8] = b"_SOURCE_REALTIME_TIMESTAMP=";
const DERIVED_ROTATION_FRACTION: u64 = 20;
const JOURNAL_FILE_SIZE_MIN: u64 = 512 * 1024;
const PAGE_SIZE: u64 = 4096;
const JOURNAL_COMPACT_SIZE_MAX: u64 = u32::MAX as u64;

#[cfg(test)]
static ARCHIVE_SYNC_CALLS: AtomicUsize = AtomicUsize::new(0);

fn sync_archive_journal_file(
    sync_on_archive: bool,
    journal_file: &mut JournalFile<MmapMut>,
) -> Result<()> {
    if !sync_on_archive {
        return Ok(());
    }
    #[cfg(test)]
    ARCHIVE_SYNC_CALLS.fetch_add(1, Ordering::Relaxed);
    journal_file.sync()?;
    Ok(())
}

/// Tracks rotation state for size and count limits.
pub struct Log {
    poisoned: bool,
    root_rotation: RotationPolicy,
    root_result: Option<RootRetentionResult>,
    #[cfg(test)]
    root_faults: root_retention::RootFaults,
    /// Makes the next writes report a full active file.
    #[cfg(test)]
    injected_file_full: u32,
    /// Makes the next attempts to create a file fail like a full disk.
    #[cfg(test)]
    injected_create_failures: u32,
    configured_dir: PathBuf,
    chain: OwnedChain,
    config: Config,
    active_file: Option<ActiveFile>,
    rotation_state: RotationState,
    boot_id: uuid::Uuid,
    seqnum_id: uuid::Uuid,
    current_seqnum: u64,
    clock: RealtimeClock,
    last_boot_clock: Option<(uuid::Uuid, u64)>,
    lifecycle_observer: Option<Arc<dyn LogLifecycleObserver>>,
    artifact_sizer: Option<Arc<dyn LogArtifactSizer>>,
    retention_on_open_applied: bool,
    boot_id_field: Vec<u8>,
    source_realtime_field: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLifecycleReason {
    Append,
    EagerOpen,
    Rotation,
    Retention,
    /// An earlier process did not close the file.
    Recovery,
}

#[derive(Debug, Clone)]
pub enum LogLifecycleEvent {
    Created {
        active: repository::File,
        reason: LogLifecycleReason,
    },
    /// Reports a file finalized without a successor, or closed at startup
    /// because an earlier process did not close it. If rotation retries
    /// creation, Archived precedes retention and a successful retry reports
    /// Created with the rotation reason.
    Archived {
        archived: repository::File,
        reason: LogLifecycleReason,
    },
    Rotated {
        archived: repository::File,
        active: repository::File,
    },
    RetainedDeleted {
        files: Vec<repository::File>,
    },
}

pub trait LogLifecycleObserver: Send + Sync {
    fn on_event(&self, event: &LogLifecycleEvent);
}

pub trait LogArtifactSizer: Send + Sync {
    fn journal_artifact_size(&self, journal_path: &Path) -> Result<u64>;
}

impl Log {
    /// An uncertain writer must only be dropped, closed or restarted.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
            || self
                .active_file
                .as_ref()
                .is_some_and(|file| file.writer.is_poisoned())
    }

    /// Leaves the active file as it is and starts again, like a new process
    /// after a crash: the file is closed, and the next entry gets a new one.
    /// On failure the log does not change.
    pub fn restart(&mut self) -> Result<()> {
        self.validate_root_hooks()?;
        let mut config = self.config.clone();
        config.rotation_policy = self.root_rotation;
        let restarted = Self::new_inner(
            &self.configured_dir,
            config,
            self.lifecycle_observer.clone(),
            self.artifact_sizer.clone(),
        )?;
        self.poisoned = true;
        *self = restarted;
        Ok(())
    }

    fn ensure_healthy(&self) -> Result<()> {
        self.validate_root_hooks()?;
        if self.is_poisoned() {
            Err(JournalError::WriterPoisoned.into())
        } else {
            Ok(())
        }
    }

    fn duration_to_micros(duration: std::time::Duration) -> u64 {
        duration.as_micros().try_into().unwrap_or(u64::MAX)
    }

    fn peek_entry_realtime(&self, timestamps: &EntryTimestamps) -> u64 {
        let candidate = timestamps
            .entry_realtime_usec
            .unwrap_or_else(|| Microseconds::now().get());
        let last_seen = self.clock.last_seen().get();
        if candidate > last_seen {
            candidate
        } else {
            last_seen.saturating_add(1)
        }
    }

    /// Refuses timestamps systemd rejects before rotation can create files or
    /// the clocks advance, so a bad input never becomes a floor. `monotonic`
    /// is the value after the boot floor clamp, the one that gets written.
    fn check_entry_timestamps(&self, realtime: u64, monotonic: u64) -> Result<()> {
        if journal_core::file::valid_realtime(realtime)
            && journal_core::file::valid_monotonic(monotonic)
        {
            Ok(())
        } else {
            Err(JournalError::TimestampOutOfRange.into())
        }
    }

    fn clock_state(&self) -> (u64, Option<(uuid::Uuid, u64)>) {
        (self.clock.last_seen().get(), self.last_boot_clock)
    }

    fn restore_clock_state(&mut self, (realtime, boot_clock): (u64, Option<(uuid::Uuid, u64)>)) {
        self.clock = RealtimeClock::with_initial(Microseconds::new(realtime));
        self.last_boot_clock = boot_clock;
    }

    /// Whether the entry should be retried once in a new file. An entry that
    /// does not fit an empty file is refused.
    fn active_file_full(&self, result: &Result<()>) -> bool {
        matches!(
            result,
            Err(WriterError::Journal(JournalError::JournalFileFull))
        ) && self
            .active_file
            .as_ref()
            .is_some_and(|file| file.journal_file.journal_header_ref().n_entries > 0)
    }

    fn should_rotate_for_realtime(&self, realtime: u64) -> bool {
        let Some(active_file) = &self.active_file else {
            return true;
        };
        // A policy update can observe metadata above a tiny size limit before
        // the first entry. Root history must never contain empty archives.
        if self.config.root_retention
            && active_file.journal_file.journal_header_ref().n_entries == 0
        {
            return false;
        }
        if self.rotation_state.should_rotate() {
            return true;
        }
        let Some(max_duration) = self.config.rotation_policy.duration_of_journal_file else {
            return false;
        };
        let header = active_file.journal_file.journal_header_ref();
        header.n_entries > 0
            && header.head_entry_realtime > 0
            && realtime.saturating_sub(header.head_entry_realtime)
                >= Self::duration_to_micros(max_duration)
    }

    fn append_rotation_reason(&self) -> LogLifecycleReason {
        if self.active_file.is_none() {
            LogLifecycleReason::Append
        } else {
            LogLifecycleReason::Rotation
        }
    }

    fn prepare_append_for_realtime(&mut self, entry_realtime: u64) -> Result<()> {
        self.ensure_healthy()?;
        self.apply_retention_on_open()?;
        let opened_first_active = self.active_file.is_none();
        if self.should_rotate_for_realtime(entry_realtime) {
            self.rotate(entry_realtime, self.append_rotation_reason())?;
            if opened_first_active {
                self.retention_on_open_applied = true;
            }
        }
        self.apply_retention_on_open()
    }

    fn raw_items_for_policy<'a>(&self, items: &'a [&'a [u8]]) -> Result<Option<Vec<&'a [u8]>>> {
        if self.config.field_name_policy != FieldNamePolicy::JournalApp {
            for item in items {
                journal_core::file::writer::accept_entry_field(
                    EntryField::raw(item),
                    self.config.field_name_policy,
                )?;
            }
            return Ok(None);
        }
        let filtered_items = filter_raw_items_for_journal_app(items)?;
        if filtered_items.is_empty() {
            return Err(WriterError::EmptyEntry);
        }
        Ok(Some(filtered_items))
    }

    fn structured_fields_for_policy<'a>(
        &self,
        fields: &'a [StructuredField<'a>],
    ) -> Result<Option<Vec<StructuredField<'a>>>> {
        if self.config.field_name_policy != FieldNamePolicy::JournalApp {
            for field in fields {
                journal_core::file::writer::accept_entry_field(
                    EntryField::Structured(*field),
                    self.config.field_name_policy,
                )?;
            }
            return Ok(None);
        }
        let filtered_fields = filter_structured_fields_for_journal_app(fields);
        if filtered_fields.is_empty() {
            return Err(WriterError::EmptyEntry);
        }
        Ok(Some(filtered_fields))
    }

    fn apply_retention(&mut self, protected_file: Option<&repository::File>) -> Result<()> {
        if self.config.root_retention {
            return self.automatic_root_retention(false);
        }
        if let Some(sizer) = &self.artifact_sizer {
            self.chain.refresh_retained_sizes(|file| {
                sizer.journal_artifact_size(Path::new(file.path()))
            })?;
        }
        let retention = self
            .chain
            .retain(&self.config.retention_policy, protected_file);
        let deleted_files = retention.deleted_files;
        if !deleted_files.is_empty()
            && let Some(observer) = &self.lifecycle_observer
        {
            observer.on_event(&LogLifecycleEvent::RetainedDeleted {
                files: deleted_files,
            });
        }
        if let Some(error) = retention.error {
            return Err(error);
        }

        Ok(())
    }

    fn apply_retention_on_open(&mut self) -> Result<()> {
        if self.retention_on_open_applied || self.active_file.is_none() {
            return Ok(());
        }
        if self.config.root_retention {
            self.automatic_root_retention(false)?;
        } else {
            self.enforce_retention()?;
        }
        self.retention_on_open_applied = true;
        Ok(())
    }

    fn capture_realtime(&mut self, timestamps: &EntryTimestamps) -> u64 {
        match timestamps.entry_realtime_usec {
            Some(ts) => self.clock.observe(Microseconds::new(ts)).get(),
            None => self.clock.now().get(),
        }
    }

    fn require_entry_monotonic(timestamps: &EntryTimestamps) -> Result<u64> {
        timestamps.entry_monotonic_usec.ok_or_else(|| {
            WriterError::InvalidConfig("entry monotonic timestamp is required".to_string())
        })
    }

    /// Creates a new journal log.
    pub fn new(path: &Path, config: Config) -> Result<Self> {
        Self::new_inner(path, config, None, None)
    }

    pub fn new_with_lifecycle_observer(
        path: &Path,
        config: Config,
        observer: Arc<dyn LogLifecycleObserver>,
    ) -> Result<Self> {
        Self::new_inner(path, config, Some(observer), None)
    }

    pub fn new_with_hooks(
        path: &Path,
        config: Config,
        observer: Option<Arc<dyn LogLifecycleObserver>>,
        artifact_sizer: Option<Arc<dyn LogArtifactSizer>>,
    ) -> Result<Self> {
        Self::new_inner(path, config, observer, artifact_sizer)
    }

    fn new_inner(
        path: &Path,
        config: Config,
        lifecycle_observer: Option<Arc<dyn LogLifecycleObserver>>,
        artifact_sizer: Option<Arc<dyn LogArtifactSizer>>,
    ) -> Result<Self> {
        if config.root_retention && artifact_sizer.is_some() {
            return Err(WriterError::InvalidConfig(
                "root retention does not support artifact sizing hooks".into(),
            ));
        }
        // Journal file registration needs absolute paths. Resolve relative ones
        // once, lexically. Absolute ones stay exactly as
        // given: `std::path::absolute` would drop `.` components, and a root
        // spelled `<symlink>/.` passes the root-retention lstat check only as given.
        let path = &if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::path::absolute(path)
                .map_err(|e| WriterError::InvalidPath(format!("invalid log directory: {e}")))?
        };
        let root_rotation = config.rotation_policy;
        let startup = build_startup_state(path, config)?;

        let mut log = Log {
            poisoned: false,
            root_rotation,
            root_result: None,
            #[cfg(test)]
            root_faults: root_retention::RootFaults::default(),
            #[cfg(test)]
            injected_file_full: 0,
            #[cfg(test)]
            injected_create_failures: 0,
            configured_dir: path.to_path_buf(),
            chain: startup.chain,
            config: startup.config,
            active_file: startup.active_file,
            rotation_state: startup.rotation_state,
            boot_id: startup.boot_id,
            seqnum_id: startup.seqnum_id,
            current_seqnum: startup.current_seqnum,
            clock: startup.clock,
            last_boot_clock: startup.last_boot_clock,
            lifecycle_observer,
            artifact_sizer,
            retention_on_open_applied: false,
            boot_id_field: format!("_BOOT_ID={}", startup.boot_id.as_simple()).into_bytes(),
            source_realtime_field: Vec::with_capacity(SOURCE_REALTIME_PREFIX.len() + 20),
        };
        for archived in startup.crashed_files {
            log.emit_lifecycle_event(&LogLifecycleEvent::Archived {
                archived,
                reason: LogLifecycleReason::Recovery,
            });
        }
        if log.config.open_mode == LogOpenMode::Eager && log.active_file.is_none() {
            let realtime = log.peek_entry_realtime(&EntryTimestamps::default());
            log.rotate(realtime, LogLifecycleReason::EagerOpen)?;
            log.retention_on_open_applied = true;
        }
        if log.config.root_retention {
            log.automatic_root_retention(true)?;
            log.retention_on_open_applied = log.active_file.is_some();
        } else {
            log.apply_retention_on_open()?;
        }
        Ok(log)
    }

    pub fn with_lifecycle_observer(mut self, observer: Arc<dyn LogLifecycleObserver>) -> Self {
        self.lifecycle_observer = Some(observer);
        self
    }

    /// Installs custom accounting for default machine-local retention.
    /// In root mode this infallible builder leaves an invalid configuration:
    /// mutating methods return `InvalidConfig`, and close/drop release resources
    /// without archiving or pruning. Prefer `new_with_hooks` for eager validation.
    pub fn with_artifact_sizer(mut self, sizer: Arc<dyn LogArtifactSizer>) -> Self {
        self.artifact_sizer = Some(sizer);
        self
    }

    /// Writes a journal entry.
    ///
    /// This compatibility method always returns an error under the strict
    /// writer contract. Use [`Log::write_entry_with_timestamps`] and provide
    /// an explicit entry monotonic timestamp.
    #[deprecated(
        since = "0.7.2",
        note = "use write_entry_with_timestamps and provide an explicit entry monotonic timestamp"
    )]
    pub fn write_entry(
        &mut self,
        items: &[&[u8]],
        source_realtime_usec: Option<u64>,
    ) -> Result<()> {
        self.write_entry_with_timestamps(
            items,
            EntryTimestamps {
                source_realtime_usec,
                ..EntryTimestamps::default()
            },
        )
    }

    /// Writes a journal entry with optional source and entry timestamp overrides.
    ///
    /// Overrides are safe by construction:
    /// - entry realtime is clamped to strict monotonic progression (`last + 1us` floor)
    /// - entry monotonic advances past the latest retained timestamp for the effective boot
    pub fn write_entry_with_timestamps(
        &mut self,
        items: &[&[u8]],
        timestamps: EntryTimestamps,
    ) -> Result<()> {
        if items.is_empty() {
            return Err(WriterError::EmptyEntry);
        }
        let monotonic = Self::require_entry_monotonic(&timestamps)?;

        let entry_realtime = self.peek_entry_realtime(&timestamps);
        self.ensure_healthy()?;
        let filtered_items = self.raw_items_for_policy(items)?;
        let boot_id = self.boot_id;
        let monotonic = self.clamp_boot_monotonic(boot_id, monotonic)?;
        // Refuse before rotation can create files or the clocks advance.
        self.check_entry_timestamps(entry_realtime, monotonic)?;
        self.prepare_append_for_realtime(entry_realtime)?;
        let write_items = filtered_items.as_deref().unwrap_or(items);

        let clocks = self.clock_state();
        let realtime = self.capture_realtime(&timestamps);
        let options = self.low_level_entry_options(EntryWriteOptions::default().boot_id(boot_id));
        let mut result = self.write_raw_entry_fields(
            write_items,
            timestamps.source_realtime_usec,
            realtime,
            monotonic,
            options,
        );
        if self.active_file_full(&result) {
            result = self
                .rotate(realtime, LogLifecycleReason::Rotation)
                .and_then(|()| {
                    self.write_raw_entry_fields(
                        write_items,
                        timestamps.source_realtime_usec,
                        realtime,
                        monotonic,
                        options,
                    )
                });
        }
        if result.is_err() && !self.is_poisoned() {
            // Refused before mutation: leave the clocks where they were.
            self.restore_clock_state(clocks);
        }
        result?;
        self.last_boot_clock = Some((boot_id, monotonic));

        let active_file = self.active_file.as_ref().unwrap();
        self.rotation_state.update(&active_file.writer);
        self.current_seqnum += 1;

        Ok(())
    }

    /// Writes a journal entry from structured field names and binary-safe values.
    ///
    /// This is the preferred path when the producer already has split field
    /// names and values. If `source_realtime_usec` is provided, a
    /// `_SOURCE_REALTIME_TIMESTAMP` field is added.
    ///
    /// This compatibility method always returns an error under the strict
    /// writer contract. Use [`Log::write_fields_with_timestamps`] and provide
    /// an explicit entry monotonic timestamp.
    #[deprecated(
        since = "0.7.2",
        note = "use write_fields_with_timestamps and provide an explicit entry monotonic timestamp"
    )]
    pub fn write_fields(
        &mut self,
        fields: &[StructuredField<'_>],
        source_realtime_usec: Option<u64>,
    ) -> Result<()> {
        self.write_fields_with_timestamps(
            fields,
            EntryTimestamps {
                source_realtime_usec,
                ..EntryTimestamps::default()
            },
        )
    }

    /// Writes structured fields with optional source and entry timestamp overrides.
    ///
    /// Entry monotonic timestamp is required. Entry realtime and monotonic
    /// overrides use the same clamping rules as
    /// [`Log::write_entry_with_timestamps`].
    pub fn write_fields_with_timestamps(
        &mut self,
        fields: &[StructuredField<'_>],
        timestamps: EntryTimestamps,
    ) -> Result<()> {
        self.write_fields_with_options(fields, timestamps, EntryWriteOptions::default())
    }

    /// Writes structured fields with explicit low-level entry write options.
    ///
    /// Use this only when the caller can satisfy any invariants required by the
    /// selected [`EntryWriteOptions`], especially no duplicate full `KEY=value`
    /// payloads when `trusted_unique_payloads` is enabled.
    pub fn write_fields_with_options(
        &mut self,
        fields: &[StructuredField<'_>],
        timestamps: EntryTimestamps,
        options: EntryWriteOptions,
    ) -> Result<()> {
        if fields.is_empty() {
            return Err(WriterError::EmptyEntry);
        }
        let monotonic = Self::require_entry_monotonic(&timestamps)?;

        let entry_realtime = self.peek_entry_realtime(&timestamps);
        self.ensure_healthy()?;
        let filtered_fields = self.structured_fields_for_policy(fields)?;
        let boot_id = options.boot_id.unwrap_or(self.boot_id);
        let monotonic = self.clamp_boot_monotonic(boot_id, monotonic)?;
        // Refuse before rotation can create files or the clocks advance.
        self.check_entry_timestamps(entry_realtime, monotonic)?;
        self.prepare_append_for_realtime(entry_realtime)?;
        let write_fields = filtered_fields.as_deref().unwrap_or(fields);

        let clocks = self.clock_state();
        let realtime = self.capture_realtime(&timestamps);
        let options = self.low_level_entry_options(options.boot_id(boot_id));
        let mut result = self.write_structured_entry_fields(
            write_fields,
            timestamps.source_realtime_usec,
            realtime,
            monotonic,
            options,
        );
        if self.active_file_full(&result) {
            result = self
                .rotate(realtime, LogLifecycleReason::Rotation)
                .and_then(|()| {
                    self.write_structured_entry_fields(
                        write_fields,
                        timestamps.source_realtime_usec,
                        realtime,
                        monotonic,
                        options,
                    )
                });
        }
        if result.is_err() && !self.is_poisoned() {
            // Refused before mutation: leave the clocks where they were.
            self.restore_clock_state(clocks);
        }
        result?;
        self.last_boot_clock = Some((boot_id, monotonic));

        let active_file = self.active_file.as_ref().unwrap();
        self.rotation_state.update(&active_file.writer);
        self.current_seqnum += 1;

        Ok(())
    }

    fn write_raw_entry_fields(
        &mut self,
        items: &[&[u8]],
        source_realtime_usec: Option<u64>,
        realtime: u64,
        monotonic: u64,
        options: EntryWriteOptions,
    ) -> Result<()> {
        #[cfg(test)]
        if self.injected_file_full > 0 {
            self.injected_file_full -= 1;
            return Err(JournalError::JournalFileFull.into());
        }
        let source_field = if let Some(timestamp_usec) = source_realtime_usec {
            self.prepare_source_realtime_field(timestamp_usec);
            Some(self.source_realtime_field.as_slice())
        } else {
            None
        };

        let total_items = items.len() + 1 + usize::from(source_field.is_some());
        if total_items <= STACK_ENTRY_REF_LIMIT {
            let mut refs = [EntryField::raw(&[]); STACK_ENTRY_REF_LIMIT];
            let mut len = 0usize;
            refs[len] = EntryField::raw(self.boot_id_field.as_slice());
            len += 1;
            if let Some(source_field) = source_field {
                refs[len] = EntryField::raw(source_field);
                len += 1;
            }
            for item in items {
                refs[len] = EntryField::raw(item);
                len += 1;
            }
            self.active_file.as_mut().unwrap().write_entry_fields(
                refs[..len].iter().copied(),
                realtime,
                monotonic,
                options,
            )?;
        } else {
            let mut refs = Vec::with_capacity(total_items);
            refs.push(EntryField::raw(self.boot_id_field.as_slice()));
            if let Some(source_field) = source_field {
                refs.push(EntryField::raw(source_field));
            }
            refs.extend(items.iter().copied().map(EntryField::raw));
            self.active_file.as_mut().unwrap().write_entry_fields(
                refs.iter().copied(),
                realtime,
                monotonic,
                options,
            )?;
        }

        Ok(())
    }

    fn write_structured_entry_fields(
        &mut self,
        fields: &[StructuredField<'_>],
        source_realtime_usec: Option<u64>,
        realtime: u64,
        monotonic: u64,
        options: EntryWriteOptions,
    ) -> Result<()> {
        #[cfg(test)]
        if self.injected_file_full > 0 {
            self.injected_file_full -= 1;
            return Err(JournalError::JournalFileFull.into());
        }
        let source_field = if let Some(timestamp_usec) = source_realtime_usec {
            self.prepare_source_realtime_field(timestamp_usec);
            Some(self.source_realtime_field.as_slice())
        } else {
            None
        };

        let boot_id = options.boot_id.unwrap_or(self.boot_id);
        let override_field;
        let boot_field = if boot_id == self.boot_id {
            self.boot_id_field.as_slice()
        } else {
            override_field = boot::boot_id_payload(boot_id);
            override_field.as_slice()
        };
        let total_items = fields.len() + 1 + usize::from(source_field.is_some());
        if total_items <= STACK_ENTRY_REF_LIMIT {
            let mut refs = [EntryField::raw(&[]); STACK_ENTRY_REF_LIMIT];
            let mut len = 0usize;
            refs[len] = EntryField::raw(boot_field);
            len += 1;
            if let Some(source_field) = source_field {
                refs[len] = EntryField::raw(source_field);
                len += 1;
            }
            for field in fields {
                refs[len] = EntryField::Structured(*field);
                len += 1;
            }
            self.active_file.as_mut().unwrap().write_entry_fields(
                refs[..len].iter().copied(),
                realtime,
                monotonic,
                options,
            )?;
        } else {
            let mut refs = Vec::with_capacity(total_items);
            refs.push(EntryField::raw(boot_field));
            if let Some(source_field) = source_field {
                refs.push(EntryField::raw(source_field));
            }
            refs.extend(fields.iter().copied().map(EntryField::Structured));
            self.active_file.as_mut().unwrap().write_entry_fields(
                refs.iter().copied(),
                realtime,
                monotonic,
                options,
            )?;
        }

        Ok(())
    }

    fn low_level_entry_options(&self, options: EntryWriteOptions) -> EntryWriteOptions {
        options.field_name_policy(log_writer_field_name_policy(self.config.field_name_policy))
    }

    fn prepare_source_realtime_field(&mut self, timestamp_usec: u64) {
        self.source_realtime_field.clear();
        self.source_realtime_field
            .extend_from_slice(SOURCE_REALTIME_PREFIX);
        let mut buffer = ItoaBuffer::new();
        self.source_realtime_field
            .extend_from_slice(buffer.format(timestamp_usec).as_bytes());
    }

    /// Syncs all written data to disk, ensuring durability.
    ///
    /// This should be called after writing a batch of log entries to ensure
    /// they are persisted to disk before acknowledging the request.
    pub fn sync(&mut self) -> Result<()> {
        self.ensure_healthy()?;
        if let Some(active_file) = &mut self.active_file {
            self.poisoned = true;
            active_file.journal_file.sync()?;
            self.poisoned = false;
        }
        Ok(())
    }

    /// Archives and closes the active file.
    ///
    /// In strict systemd naming mode this renames `<source>.journal` to the
    /// chain filename before retention, so an explicit close
    /// leaves only archived files. `Drop` remains best-effort for callers
    /// that do not explicitly close.
    pub fn close(self) -> Result<()> {
        self.close_impl(true)
    }

    /// Archives and closes the active file without applying retention.
    ///
    /// Use before reopening with a changed policy. This consumes the writer
    /// and preserves [`Self::close`]'s archive and durability behavior; the
    /// caller owns subsequent retention enforcement.
    pub fn close_without_retention(self) -> Result<()> {
        self.close_impl(false)
    }

    fn close_impl(mut self, enforce_retention: bool) -> Result<()> {
        if let Err(error) = self.validate_root_hooks() {
            self.active_file.take();
            return Err(error);
        }
        if self.config.root_retention {
            self.ensure_healthy()?;
            if self.active_file.is_none() {
                return Ok(());
            }
            let mut deleted_files = 0;
            self.archive_root_active(LogLifecycleReason::Retention, &mut deleted_files)?;
            if enforce_retention && deleted_files == 0 {
                self.automatic_root_retention(false)?;
            }
            return Ok(());
        }
        if self.is_poisoned() {
            self.active_file.take();
            return Err(JournalError::WriterPoisoned.into());
        }
        let Some(mut active_file) = self.active_file.take() else {
            return Ok(());
        };

        let n_entries = active_file.journal_file.journal_header_ref().n_entries;
        if self.config.strict_systemd_naming && n_entries == 0 {
            match std::fs::remove_file(active_file.repository_file.path()) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
            self.chain.remove_tracked_file(&active_file.repository_file);
            return Ok(());
        }

        self.chain.update_file_size(
            &active_file.repository_file,
            active_file.current_file_size(),
        );
        active_file.mark_archived();
        sync_archive_journal_file(self.config.sync_on_archive, &mut active_file.journal_file)?;

        let protected_file = if self.config.strict_systemd_naming {
            let header = active_file.journal_file.journal_header_ref();
            self.chain.archive_file(
                &active_file.repository_file,
                uuid::Uuid::from_bytes(header.seqnum_id),
                header.head_entry_seqnum,
                header.head_entry_realtime,
            )?
        } else {
            active_file.repository_file.clone()
        };

        if enforce_retention {
            self.apply_retention(Some(&protected_file))?;
        }

        Ok(())
    }

    pub fn active_file(&self) -> Option<&repository::File> {
        self.active_file
            .as_ref()
            .map(|active_file| &active_file.repository_file)
    }

    pub fn active_path(&self) -> Option<&Path> {
        self.active_file
            .as_ref()
            .map(|active_file| Path::new(active_file.repository_file.path()))
    }

    /// Returns the directory passed to the constructor, made absolute against
    /// the working directory at construction time.
    pub fn configured_directory(&self) -> &Path {
        &self.configured_dir
    }

    pub fn journal_directory(&self) -> &Path {
        &self.chain.path
    }

    pub fn machine_id(&self) -> uuid::Uuid {
        self.chain.machine_id
    }

    pub fn boot_id(&self) -> uuid::Uuid {
        self.boot_id
    }

    pub fn source(&self) -> &journal_registry::Source {
        &self.chain.source
    }

    /// Applies the configured retention policy without requiring a rotation or
    /// close. By default, the current active file is counted in retention
    /// envelopes and protected from deletion. Root mode delegates to
    /// [`Self::maintain_root_retention`], which may finalize an expired active
    /// file or one requiring new allocation geometry before pruning.
    pub fn enforce_retention(&mut self) -> Result<()> {
        self.ensure_healthy()?;
        if self.config.root_retention {
            return self
                .maintain_root_retention(std::time::SystemTime::now())
                .map(|_| ());
        }
        let protected_file = if let Some(active_file) = &self.active_file {
            self.chain.update_file_size(
                &active_file.repository_file,
                active_file.current_file_size(),
            );
            Some(active_file.repository_file.clone())
        } else {
            None
        };
        self.apply_retention(protected_file.as_ref())
    }

    fn update_active_file_size(&mut self) {
        if let Some(active_file) = &self.active_file {
            self.chain.update_file_size(
                &active_file.repository_file,
                active_file.current_file_size(),
            );
        }
    }

    fn prepare_initial_rotation(&mut self) -> Result<()> {
        self.update_active_file_size();
        if self.active_file.is_none() && self.config.strict_systemd_naming {
            self.chain
                .archive_existing_active_file(self.config.sync_on_archive)?;
        }
        Ok(())
    }

    fn archive_rotated_file(&mut self, old_file: &ActiveFile) -> Result<repository::File> {
        if !self.config.strict_systemd_naming {
            return Ok(old_file.repository_file.clone());
        }
        let old_header = old_file.journal_file.journal_header_ref();
        self.chain.archive_file(
            &old_file.repository_file,
            uuid::Uuid::from_bytes(old_header.seqnum_id),
            old_header.head_entry_seqnum,
            old_header.head_entry_realtime,
        )
    }

    /// Archives the outgoing file and keeps its place in the sequence, so that a
    /// later write can continue it when no successor can be created now. Returns
    /// the archive and the options of the successor.
    fn archive_outgoing_file(
        &mut self,
        mut old_file: ActiveFile,
    ) -> Result<(repository::File, JournalFileOptions)> {
        old_file.mark_archived();
        sync_archive_journal_file(self.config.sync_on_archive, &mut old_file.journal_file)?;
        let archived = self.archive_rotated_file(&old_file)?;
        self.seqnum_id =
            uuid::Uuid::from_bytes(old_file.journal_file.journal_header_ref().seqnum_id);
        self.current_seqnum = old_file.writer.next_seqnum() - 1;
        // Root allocation checks and all new root files use current config. A
        // recovered file may have a different compact layout.
        let options = if self.config.root_retention {
            self.new_file_options()
        } else {
            old_file.journal_file.successor_options(
                self.config.rotation_policy.size_of_journal_file,
                self.config.file_mode,
            )
        };
        Ok((archived, options))
    }

    fn new_file_options(&self) -> JournalFileOptions {
        startup::configured_file_options(
            &self.config,
            self.chain.machine_id,
            self.boot_id,
            self.seqnum_id,
        )
    }

    /// Leaves the log poisoned only when a failed attempt left its file behind:
    /// another attempt would truncate it.
    fn try_create_file(
        &mut self,
        head_realtime: u64,
        options: JournalFileOptions,
    ) -> Result<ActiveFile> {
        self.poisoned = true;
        let head_seqnum = self.current_seqnum + 1;
        let repository_file = if self.config.strict_systemd_naming {
            self.chain.create_active_file()?
        } else {
            self.chain
                .create_chain_file(self.seqnum_id, head_seqnum, head_realtime)?
        };
        let result = self.create_file(repository_file.clone(), options, head_seqnum);
        if result.is_err() {
            match std::fs::symlink_metadata(repository_file.path()) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return result,
            }
            self.chain.remove_tracked_file(&repository_file);
        }
        self.poisoned = false;
        result
    }

    fn create_file(
        &mut self,
        repository_file: repository::File,
        options: JournalFileOptions,
        head_seqnum: u64,
    ) -> Result<ActiveFile> {
        #[cfg(test)]
        if self.injected_create_failures > 0 {
            self.injected_create_failures -= 1;
            let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
            return Err(JournalError::from(full).into());
        }
        ActiveFile::create(
            repository_file,
            options,
            self.boot_id,
            head_seqnum,
            &self.config,
        )
    }

    fn emit_lifecycle_event(&self, event: &LogLifecycleEvent) {
        if let Some(observer) = &self.lifecycle_observer {
            observer.on_event(event);
        }
    }

    fn protected_active_file(&self) -> Option<repository::File> {
        self.active_file
            .as_ref()
            .map(|active_file| active_file.repository_file.clone())
    }

    #[tracing::instrument(skip_all, fields(active_file))]
    fn rotate(&mut self, head_realtime: u64, reason: LogLifecycleReason) -> Result<()> {
        self.ensure_healthy()?;
        if self.config.root_retention {
            self.preflight_root_rotation()?;
        }
        self.poisoned = true;
        self.prepare_initial_rotation()?;
        let (mut archived, options) = match self.active_file.take() {
            Some(old_file) => {
                let (archived, options) = self.archive_outgoing_file(old_file)?;
                (Some(archived), options)
            }
            None => (None, self.new_file_options()),
        };
        let new_file = match self.try_create_file(head_realtime, options.clone()) {
            Ok(new_file) => new_file,
            Err(error) => {
                // Report the outgoing archive before retention can remove it.
                // A retry then creates a file with no pending archive.
                if let Some(archived) = archived.take() {
                    self.emit_lifecycle_event(&LogLifecycleEvent::Archived {
                        archived,
                        reason: LogLifecycleReason::Rotation,
                    });
                }
                if self.poisoned {
                    return Err(error);
                }
                self.apply_retention(None)?;
                self.try_create_file(head_realtime, options)?
            }
        };
        let active = new_file.repository_file.clone();
        let lifecycle_event = match archived {
            Some(archived) => LogLifecycleEvent::Rotated { archived, active },
            None => LogLifecycleEvent::Created { active, reason },
        };

        tracing::Span::current().record("new_file", new_file.repository_file.path());

        self.active_file = Some(new_file);
        if self.config.root_retention {
            self.retention_on_open_applied = false;
        }
        self.poisoned = false;
        self.rotation_state.reset();
        self.update_active_file_size();
        self.emit_lifecycle_event(&lifecycle_event);

        // Retention runs after the post-rotation current file is known, so the
        // tracked current file counts in the envelope and is never deleted.
        let protected_file = self.protected_active_file();
        self.apply_retention(protected_file.as_ref())?;
        self.retention_on_open_applied = true;

        Ok(())
    }

    /// Writes a journal entry from a serializable value.
    ///
    /// This method serializes the value to JSON, flattens it, and writes it to the journal.
    /// The flattened structure converts nested JSON into KEY=VALUE pairs suitable for journal entries.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use serde::Serialize;
    /// use journal_log_writer::{Config, EntryTimestamps, Log, RotationPolicy, RetentionPolicy};
    /// use journal_registry::Origin;
    /// use std::path::Path;
    ///
    /// #[derive(Serialize)]
    /// struct LogEntry {
    ///     message: String,
    ///     level: String,
    ///     user: User,
    /// }
    ///
    /// #[derive(Serialize)]
    /// struct User {
    ///     id: u64,
    ///     name: String,
    /// }
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let origin = Origin {
    ///     machine_id: Some("00112233445566778899aabbccddeeff".parse()?),
    ///     namespace: None,
    ///     source: journal_registry::Source::System,
    /// };
    /// let config = Config::new(origin, RotationPolicy::default(), RetentionPolicy::default())
    ///     .with_boot_id("ffeeddccbbaa99887766554433221100".parse()?);
    /// let mut log = Log::new(Path::new("/tmp/test-journal"), config)?;
    ///
    /// let entry = LogEntry {
    ///     message: "User logged in".to_string(),
    ///     level: "INFO".to_string(),
    ///     user: User {
    ///         id: 42,
    ///         name: "alice".to_string(),
    ///     },
    /// };
    ///
    /// // This will write fields like:
    /// // MESSAGE=User logged in
    /// // LEVEL=INFO
    /// // USER_ID=42
    /// // USER_NAME=alice
    /// let timestamps = EntryTimestamps::default()
    ///     .with_entry_realtime_usec(1_700_000_000_000_000)
    ///     .with_entry_monotonic_usec(1);
    /// log.write_structured_with_timestamps(&entry, timestamps)?;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(feature = "serde-api")]
    #[deprecated(
        since = "0.7.2",
        note = "use write_structured_with_timestamps and provide an explicit entry monotonic timestamp"
    )]
    pub fn write_structured<T: serde::Serialize>(&mut self, value: &T) -> Result<()> {
        self.write_structured_with_timestamps(value, EntryTimestamps::default())
    }

    /// Writes a journal entry from a serializable value with explicit timestamps.
    #[cfg(feature = "serde-api")]
    pub fn write_structured_with_timestamps<T: serde::Serialize>(
        &mut self,
        value: &T,
        timestamps: EntryTimestamps,
    ) -> Result<()> {
        // Serialize to JSON value
        let json_value = serde_json::to_value(value).map_err(|e| {
            WriterError::Serialization(format!("failed to serialize to JSON: {}", e))
        })?;

        // Flatten the JSON structure - requires a JSON object (Map)
        let flattened = if let serde_json::Value::Object(map) = json_value {
            flatten_json_map(&map)
        } else {
            // If not an object, return error
            return Err(WriterError::Serialization(
                "value must be a JSON object, not a primitive or array".to_string(),
            ));
        };

        // Convert to journal field format (KEY=VALUE)
        let mut fields: Vec<Vec<u8>> = Vec::with_capacity(flattened.len());

        for (key, value) in flattened.iter() {
            // Convert key to uppercase and replace dots with underscores
            // (journal convention)
            let journal_key = key.to_uppercase().replace('.', "_");

            // Format as KEY=VALUE
            let field = match value {
                serde_json::Value::String(s) => {
                    format!("{}={}", journal_key, s)
                }
                serde_json::Value::Number(n) => {
                    format!("{}={}", journal_key, n)
                }
                serde_json::Value::Bool(b) => {
                    format!("{}={}", journal_key, if *b { "true" } else { "false" })
                }
                serde_json::Value::Null => {
                    format!("{}=", journal_key)
                }
                // Arrays and objects should be flattened already, but just in case
                _ => {
                    format!("{}={}", journal_key, value)
                }
            };

            fields.push(field.into_bytes());
        }

        // Convert Vec<Vec<u8>> to Vec<&[u8]> for write_entry
        let field_refs: Vec<&[u8]> = fields.iter().map(|f| f.as_slice()).collect();

        self.write_entry_with_timestamps(&field_refs, timestamps)
    }
}

#[cfg(all(test, feature = "serde-api"))]
mod serde_api_tests;

impl Drop for Log {
    fn drop(&mut self) {
        if self.is_poisoned() || self.validate_root_hooks().is_err() {
            return;
        }
        if self.config.root_retention {
            let mut deleted_files = 0;
            let _ = self.archive_root_active(LogLifecycleReason::Retention, &mut deleted_files);
            return;
        }
        if let Some(ref mut active_file) = self.active_file {
            // Keep the active path stable on close so file-backed readers that
            // already follow system.journal can finish. The next writer startup
            // archives this stale active file before creating a fresh one.
            active_file.mark_archived();

            // Best/Last-effort sync just to be on the cautious side.
            let _ = sync_archive_journal_file(
                self.config.sync_on_archive,
                &mut active_file.journal_file,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use journal_registry::Origin;
    use std::sync::Mutex;
    use tempfile::TempDir;

    pub(super) static ARCHIVE_SYNC_TEST_LOCK: Mutex<()> = Mutex::new(());

    // The core refusal itself is covered by journal-core
    // append_refuses_entry_that_could_reach_four_gib.
    fn unrotated_config() -> Config {
        Config::new(
            Origin {
                machine_id: Some(test_uuid(1)),
                namespace: None,
                source: journal_registry::Source::System,
            },
            RotationPolicy::default(),
            RetentionPolicy::default(),
        )
        .with_boot_id(test_uuid(2))
    }

    #[test]
    fn log_continues_in_new_file_when_active_file_is_full() {
        // Rotation archives, which the archive-sync tests count.
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");
        for structured in [false, true] {
            let dir = TempDir::new().unwrap();
            let mut log = Log::new(dir.path(), unrotated_config()).unwrap();
            write_test_entry(&mut log, b"MESSAGE=first", 1_700_000_000_000_001);
            let full = log.active_file().unwrap().path().to_string();
            log.injected_file_full = 1;
            let timestamps = EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_000_000_000_002)
                .with_entry_monotonic_usec(1_700_000_000_000_002);
            if structured {
                log.write_fields_with_timestamps(
                    &[StructuredField::new(b"MESSAGE", b"second")],
                    timestamps,
                )
            } else {
                log.write_entry_with_timestamps(&[b"MESSAGE=second"], timestamps)
            }
            .unwrap_or_else(|err| panic!("structured={structured}: {err:?}"));
            let active = log.active_file().unwrap().path().to_string();
            assert_ne!(active, full, "structured={structured}: no rotation");
            assert_eq!(journal_paths(&dir).len(), 2, "structured={structured}");
            let header = log
                .active_file
                .as_ref()
                .unwrap()
                .journal_file
                .journal_header_ref();
            assert_eq!(
                (header.head_entry_seqnum, header.tail_entry_seqnum),
                (2, 2),
                "structured={structured}"
            );
        }
    }

    #[test]
    fn log_refuses_entry_that_does_not_fit_an_empty_file() {
        // Dropping the log archives, which the archive-sync tests count.
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");
        let dir = TempDir::new().unwrap();
        let mut log = Log::new(dir.path(), unrotated_config()).unwrap();
        log.injected_file_full = 2;
        let clocks = log.clock_state();
        let err = log
            .write_entry_with_timestamps(
                &[b"MESSAGE=too big"],
                EntryTimestamps::default()
                    .with_entry_realtime_usec(1_700_000_000_000_001)
                    .with_entry_monotonic_usec(1),
            )
            .expect_err("entry must not fit");
        assert!(
            matches!(err, WriterError::Journal(JournalError::JournalFileFull)),
            "{err:?}"
        );
        assert_eq!(
            log.injected_file_full, 1,
            "refused without retry on an empty file"
        );
        assert_eq!(log.clock_state(), clocks, "refused entry moved the clocks");
        assert_eq!(journal_paths(&dir).len(), 1);
    }

    #[test]
    fn log_retries_full_file_once_then_refuses() {
        // Rotation archives, which the archive-sync tests count.
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");
        let dir = TempDir::new().unwrap();
        let mut log = Log::new(dir.path(), unrotated_config()).unwrap();
        write_test_entry(&mut log, b"MESSAGE=first", 1_700_000_000_000_001);
        let full = log.active_file().unwrap().path().to_string();
        let clocks = log.clock_state();
        log.injected_file_full = 3;
        let err = log
            .write_entry_with_timestamps(
                &[b"MESSAGE=too big"],
                EntryTimestamps::default()
                    .with_entry_realtime_usec(1_700_000_000_000_002)
                    .with_entry_monotonic_usec(1_700_000_000_000_002),
            )
            .expect_err("entry must not fit");
        assert!(
            matches!(err, WriterError::Journal(JournalError::JournalFileFull)),
            "{err:?}"
        );
        assert_eq!(
            log.injected_file_full, 1,
            "one attempt in the full file, one retry in the new file"
        );
        assert_eq!(log.clock_state(), clocks, "refused entry moved the clocks");
        assert_ne!(
            log.active_file().unwrap().path(),
            full,
            "Log did not rotate away from the full file"
        );
    }

    fn test_uuid(seed: u8) -> uuid::Uuid {
        uuid::Uuid::from_bytes([seed; 16])
    }

    fn test_config() -> Config {
        Config::new(
            Origin {
                machine_id: Some(test_uuid(1)),
                namespace: None,
                source: journal_registry::Source::System,
            },
            RotationPolicy::default().with_number_of_entries(1),
            RetentionPolicy::default(),
        )
        .with_boot_id(test_uuid(2))
    }

    fn write_test_entry(log: &mut Log, message: &[u8], realtime: u64) {
        log.write_entry_with_timestamps(
            &[message],
            EntryTimestamps::default()
                .with_entry_realtime_usec(realtime)
                .with_entry_monotonic_usec(realtime),
        )
        .expect("write entry");
    }

    fn journal_paths(dir: &TempDir) -> Vec<PathBuf> {
        let journal_dir = dir.path().join(test_uuid(1).as_simple().to_string());
        let mut paths: Vec<_> = std::fs::read_dir(journal_dir)
            .expect("read journal dir")
            .map(|entry| entry.expect("read entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "journal"))
            .collect();
        paths.sort();
        paths
    }

    fn create_online_chain_active(dir: &TempDir) -> PathBuf {
        let mut log = Log::new(
            dir.path(),
            test_config()
                .with_rotation_policy(RotationPolicy::default().with_number_of_entries(10)),
        )
        .expect("create log");
        write_test_entry(&mut log, b"MESSAGE=stale-online", 1);
        log.sync().expect("sync stale online active");
        let active_path = log.active_path().expect("active path").to_path_buf();
        let active_file = log.active_file.take().expect("active file");
        drop(active_file);
        drop(log);
        active_path
    }

    #[test]
    fn default_rotation_syncs_archived_file_on_caller_path() {
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");
        ARCHIVE_SYNC_CALLS.store(0, Ordering::Relaxed);
        let dir = tempfile::tempdir().expect("create temp dir");
        let mut log = Log::new(dir.path(), test_config()).expect("create log");

        write_test_entry(&mut log, b"MESSAGE=first", 1);
        write_test_entry(&mut log, b"MESSAGE=second", 2);

        assert_eq!(
            ARCHIVE_SYNC_CALLS.load(Ordering::Relaxed),
            1,
            "default rotation should sync the outgoing archived file"
        );
    }

    #[test]
    fn sync_on_archive_false_skips_archive_sync_and_keeps_files_readable() {
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");
        ARCHIVE_SYNC_CALLS.store(0, Ordering::Relaxed);
        let dir = tempfile::tempdir().expect("create temp dir");
        let mut log =
            Log::new(dir.path(), test_config().with_sync_on_archive(false)).expect("create log");

        write_test_entry(&mut log, b"MESSAGE=first", 1);
        write_test_entry(&mut log, b"MESSAGE=second", 2);
        log.close().expect("close log");

        assert_eq!(
            ARCHIVE_SYNC_CALLS.load(Ordering::Relaxed),
            0,
            "opt-out must not sync archived files on the caller path"
        );

        let paths = journal_paths(&dir);
        assert_eq!(
            paths.len(),
            2,
            "rotation plus close should leave two journals"
        );
        for path in paths {
            let file = JournalFile::<journal_core::file::Mmap>::open_path(&path, 32 * 1024 * 1024)
                .expect("open archived journal");
            assert_eq!(file.journal_header_ref().n_entries, 1);
        }
    }

    #[test]
    fn sync_on_archive_false_skips_drop_archive_sync() {
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");
        ARCHIVE_SYNC_CALLS.store(0, Ordering::Relaxed);
        let dir = tempfile::tempdir().expect("create temp dir");

        {
            let mut log = Log::new(dir.path(), test_config().with_sync_on_archive(false))
                .expect("create log");
            write_test_entry(&mut log, b"MESSAGE=drop-opt-out", 1);
        }

        assert_eq!(
            ARCHIVE_SYNC_CALLS.load(Ordering::Relaxed),
            0,
            "opt-out must skip best-effort Drop archive sync"
        );
    }

    #[test]
    fn close_without_retention_preserves_archive_sync_policy() {
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");
        for strict in [false, true] {
            for sync in [false, true] {
                ARCHIVE_SYNC_CALLS.store(0, Ordering::Relaxed);
                let dir = tempfile::tempdir().expect("create temp dir");
                let mut log = Log::new(
                    dir.path(),
                    test_config()
                        .with_strict_systemd_naming(strict)
                        .with_sync_on_archive(sync),
                )
                .expect("create log");
                write_test_entry(&mut log, b"MESSAGE=close-without-retention", 1);
                log.close_without_retention().expect("close log");
                assert_eq!(
                    ARCHIVE_SYNC_CALLS.load(Ordering::Relaxed),
                    usize::from(sync)
                );
                let paths = journal_paths(&dir);
                assert_eq!(paths.len(), 1);
                let file =
                    JournalFile::<journal_core::file::Mmap>::open_path(&paths[0], 32 * 1024 * 1024)
                        .expect("open archive");
                assert_eq!(file.journal_header_ref().n_entries, 1);
                assert_eq!(
                    file.journal_header_ref().state,
                    journal_core::file::JournalState::Archived as u8
                );
            }
        }
    }

    #[test]
    fn strict_startup_sync_on_archive_policy_applies_to_online_chain_active() {
        let _guard = ARCHIVE_SYNC_TEST_LOCK.lock().expect("lock sync test");

        let default_dir = tempfile::tempdir().expect("create default temp dir");
        let default_active = create_online_chain_active(&default_dir);
        ARCHIVE_SYNC_CALLS.store(0, Ordering::Relaxed);
        let _default_log = Log::new(
            default_dir.path(),
            test_config()
                .with_rotation_policy(RotationPolicy::default().with_number_of_entries(10))
                .with_strict_systemd_naming(true),
        )
        .expect("open strict log");
        assert_eq!(
            ARCHIVE_SYNC_CALLS.load(Ordering::Relaxed),
            1,
            "default strict startup should sync the stale online chain file"
        );
        let file =
            JournalFile::<journal_core::file::Mmap>::open_path(&default_active, 32 * 1024 * 1024)
                .expect("open default startup archived journal");
        assert_eq!(
            file.journal_header_ref().state,
            journal_core::file::JournalState::Archived as u8
        );

        let opt_out_dir = tempfile::tempdir().expect("create opt-out temp dir");
        let opt_out_active = create_online_chain_active(&opt_out_dir);
        ARCHIVE_SYNC_CALLS.store(0, Ordering::Relaxed);
        let _opt_out_log = Log::new(
            opt_out_dir.path(),
            test_config()
                .with_rotation_policy(RotationPolicy::default().with_number_of_entries(10))
                .with_strict_systemd_naming(true)
                .with_sync_on_archive(false),
        )
        .expect("open strict opt-out log");
        assert_eq!(
            ARCHIVE_SYNC_CALLS.load(Ordering::Relaxed),
            0,
            "opt-out strict startup must not sync the stale online chain file"
        );
        let file =
            JournalFile::<journal_core::file::Mmap>::open_path(&opt_out_active, 32 * 1024 * 1024)
                .expect("open opt-out startup archived journal");
        assert_eq!(
            file.journal_header_ref().state,
            journal_core::file::JournalState::Archived as u8
        );
    }
}

#[cfg(test)]
mod disk_full_tests;

#[cfg(test)]
mod poison_tests {
    use super::*;

    #[test]
    fn poisoned_first_append_close_and_drop_preserve_active_file() {
        let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
        for compact in [false, true] {
            for explicit_close in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let config = Config::new(
                    journal_registry::Origin {
                        machine_id: Some(uuid::Uuid::from_bytes([1; 16])),
                        namespace: None,
                        source: journal_registry::Source::System,
                    },
                    RotationPolicy::default(),
                    RetentionPolicy::default(),
                )
                .with_boot_id(uuid::Uuid::from_bytes([2; 16]))
                .with_strict_systemd_naming(true)
                .with_compact(compact);
                let mut log = Log::new(dir.path(), config).unwrap();
                log.prepare_append_for_realtime(1_000_000).unwrap();
                let path = log.active_path().unwrap().to_path_buf();
                let active = log.active_file.as_mut().unwrap();
                // A bad index is discovered only after DATA and ENTRY have been
                // written. Validation failures now precede every mutation.
                active.journal_file.journal_header_mut().entry_array_offset =
                    std::num::NonZeroU64::new(8);
                assert!(
                    active
                        .write_entry_fields(
                            [EntryField::raw(b"MESSAGE=partial")],
                            1_000_000,
                            1,
                            EntryWriteOptions::default()
                        )
                        .is_err()
                );
                let header = active.journal_file.journal_header_ref();
                assert_eq!(header.n_data, 1);
                assert_eq!(header.n_entries, 0);
                assert!(log.is_poisoned());
                let before = std::fs::read(&path).unwrap();
                assert!(log.sync().is_err());
                assert!(
                    log.write_entry_with_timestamps(
                        &[b"MESSAGE=retry"],
                        EntryTimestamps::default()
                            .with_entry_realtime_usec(2_000_000)
                            .with_entry_monotonic_usec(2)
                    )
                    .is_err()
                );
                if explicit_close {
                    assert!(log.close().is_err());
                } else {
                    drop(log);
                }
                assert_eq!(std::fs::read(&path).unwrap(), before);
                assert_eq!(
                    std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
                    1
                );
            }
        }
    }

    #[test]
    fn invalid_input_keeps_log_reusable_before_rotation_or_mutation() {
        let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new(
            journal_registry::Origin {
                machine_id: Some(uuid::Uuid::from_bytes([1; 16])),
                namespace: None,
                source: journal_registry::Source::System,
            },
            RotationPolicy::default(),
            RetentionPolicy::default(),
        )
        .with_boot_id(uuid::Uuid::from_bytes([2; 16]));
        let mut log = Log::new(dir.path(), config).unwrap();
        let timestamps = EntryTimestamps::default()
            .with_entry_realtime_usec(1_000_000)
            .with_entry_monotonic_usec(1);
        assert!(
            log.write_entry_with_timestamps(&[b"MESSAGE=valid", b"invalid"], timestamps)
                .is_err()
        );
        assert!(!log.is_poisoned());
        log.write_entry_with_timestamps(&[b"MESSAGE=valid"], timestamps)
            .unwrap();
        log.close().unwrap();
    }
}
