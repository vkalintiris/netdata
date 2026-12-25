use journal_core::file::{
    Compression, DEFAULT_COMPRESS_THRESHOLD, DEFAULT_JOURNAL_FILE_MODE, FieldNamePolicy,
    normalize_compress_threshold,
};
use journal_registry::Origin;
use std::time::Duration;
use uuid::Uuid;

/// Controls whether [`Log`](crate::Log) creates or opens the active file at
/// construction time or waits for the first append.
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub enum LogOpenMode {
    /// Validate and scan the directory during construction, then create the
    /// active journal file on the first append.
    #[default]
    Lazy,
    /// Create or open the active journal file during construction. Root-mode
    /// startup maintenance may finalize it for expiry or changed allocation;
    /// the successor then remains lazy until the first append.
    Eager,
}

/// Controls how missing machine and boot identities are handled.
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub enum LogIdentityMode {
    /// Legacy mode retained only so older callers receive a clear error.
    ///
    /// The writer no longer generates its own machine or boot IDs. Callers
    /// must provide explicit IDs or call the optional host helper and pass the
    /// returned values into the config.
    #[deprecated(
        since = "0.7.2",
        note = "use LogIdentityMode::Strict and supply explicit IDs"
    )]
    Auto,
    /// Require explicit machine ID and boot ID in the config.
    #[default]
    Strict,
}

/// Controls when journal files should be rotated
///
/// A file rotates when *any* configured limit is exceeded. If all fields are `None`,
/// files never rotate automatically.
#[derive(Debug, Copy, Clone, Default)]
pub struct RotationPolicy {
    /// Maximum file size
    pub size_of_journal_file: Option<u64>,
    /// Maximum duration of head/tail entries
    pub duration_of_journal_file: Option<Duration>,
    /// Maximum number of log entries
    pub number_of_entries: Option<usize>,
}

impl RotationPolicy {
    /// Specifies the maximum journal file size.
    pub fn with_size_of_journal_file(mut self, size_of_journal_file: u64) -> Self {
        self.size_of_journal_file = Some(size_of_journal_file);
        self
    }

    /// Specifies the maximum duration between head/tail entry.
    pub fn with_duration_of_journal_file(mut self, duration_of_journal_file: Duration) -> Self {
        self.duration_of_journal_file = Some(duration_of_journal_file);
        self
    }

    /// Specifies maximum number of entries.
    pub fn with_number_of_entries(mut self, number_of_entries: usize) -> Self {
        self.number_of_entries = Some(number_of_entries);
        self
    }
}

/// Controls when old journal files should be deleted.
///
/// Old files are removed to satisfy *all* configured limits. Removal starts with
/// the oldest files first. If all fields are `None`, files are never deleted.
#[derive(Debug, Copy, Clone, Default)]
pub struct RetentionPolicy {
    /// Maximum number of journal files to keep
    pub number_of_journal_files: Option<usize>,
    /// Maximum total size of all journal files (in bytes)
    pub size_of_journal_files: Option<u64>,
    /// Maximum age of files to keep
    pub duration_of_journal_files: Option<Duration>,
}

impl RetentionPolicy {
    /// Specifies maximum number of journal files.
    pub fn with_number_of_journal_files(mut self, number_of_journal_files: usize) -> Self {
        self.number_of_journal_files = Some(number_of_journal_files);
        self
    }

    /// Specifies maximum size of journal files.
    pub fn with_size_of_journal_files(mut self, size_of_journal_files: u64) -> Self {
        self.size_of_journal_files = Some(size_of_journal_files);
        self
    }

    /// Specifies maximum duration of journal files.
    pub fn with_duration_of_journal_files(mut self, duration_of_journal_files: Duration) -> Self {
        self.duration_of_journal_files = Some(duration_of_journal_files);
        self
    }
}

/// Configuration for a journal log.
#[derive(Debug, Clone)]
pub struct Config {
    pub origin: Origin,
    /// Own retention for this dedicated root/source across machine identities.
    /// Requires strict systemd naming, no namespace and no artifact sizing hook.
    pub root_retention: bool,
    /// Policy for when to rotate active files
    pub rotation_policy: RotationPolicy,
    /// Policy for when to remove old files
    pub retention_policy: RetentionPolicy,
    /// DATA object compression algorithm.
    pub compression: Compression,
    /// Minimum uncompressed DATA payload size before compression is attempted.
    pub compression_threshold: usize,
    /// Use the systemd compact journal on-disk layout.
    pub compact: bool,
    /// Active-file creation mode.
    pub open_mode: LogOpenMode,
    /// Missing identity handling mode.
    pub identity_mode: LogIdentityMode,
    /// Optional boot ID override for new files and strict identity mode.
    pub boot_id: Option<Uuid>,
    /// Use systemd's `<source>.journal` active filename policy.
    ///
    /// The default is false so active files use the chain filename form
    /// `<source>@<seqnum_id>-<head_seqnum>-<head_realtime>.journal`.
    pub strict_systemd_naming: bool,
    /// Explicit live-reader publication cadence.
    ///
    /// `1` is the default systemd-compatible behavior, `0` disables explicit
    /// per-entry live publication, and values greater than `1` publish after
    /// every N entries.
    pub live_publish_every_entries: u64,
    /// Field-name policy for caller-provided fields.
    pub field_name_policy: FieldNamePolicy,
    /// Permission bits for newly created journal files on Unix platforms.
    ///
    /// The default follows systemd journald's 0640 journal-file mode.
    pub file_mode: u32,
    /// Sync archived journal files on the caller thread before rotation/close
    /// completes.
    ///
    /// The default is true. Setting this to false avoids caller-thread archive
    /// fsync latency; the caller then owns archived-file durability before
    /// relying on or deleting archived files.
    pub sync_on_archive: bool,
    /// Realtime floor for a fresh chain, in microseconds since the epoch.
    ///
    /// `None` (the default) starts a fresh chain at the current wall-clock
    /// time, so a caller-supplied realtime in the past is clamped forward.
    /// `Some(seed)` starts it at `seed` instead, so event-time writers can keep
    /// past timestamps that are strictly above the seed and increasing
    /// verbatim. An existing chain tail always wins. Seeds at or above
    /// `2^55 - 1` are rejected, so `seed + 1` stays a valid systemd realtime.
    pub fresh_realtime_seed_usec: Option<u64>,
}

impl Config {
    /// Creates a new log configuration.
    pub fn new(
        origin: Origin,
        rotation_policy: RotationPolicy,
        retention_policy: RetentionPolicy,
    ) -> Self {
        Self {
            origin,
            root_retention: false,
            rotation_policy,
            retention_policy,
            compression: Compression::None,
            compression_threshold: DEFAULT_COMPRESS_THRESHOLD,
            compact: false,
            open_mode: LogOpenMode::Lazy,
            identity_mode: LogIdentityMode::Strict,
            boot_id: None,
            strict_systemd_naming: false,
            live_publish_every_entries: 1,
            field_name_policy: FieldNamePolicy::Journald,
            file_mode: DEFAULT_JOURNAL_FILE_MODE,
            sync_on_archive: true,
            fresh_realtime_seed_usec: None,
        }
    }

    pub fn with_root_retention(mut self, enabled: bool) -> Self {
        self.root_retention = enabled;
        self
    }

    /// Specifies the rotation policy of the log directory
    pub fn with_rotation_policy(mut self, policy: RotationPolicy) -> Self {
        self.rotation_policy = policy;
        self
    }

    /// Specifies the retention policy of the log directory
    pub fn with_retention_policy(mut self, policy: RetentionPolicy) -> Self {
        self.retention_policy = policy;
        self
    }

    pub fn with_compression(mut self, compression: Compression) -> Self {
        self.compression = compression;
        self
    }

    pub fn with_compression_threshold(mut self, threshold: usize) -> Self {
        self.compression_threshold = normalize_compress_threshold(threshold);
        self
    }

    pub fn with_compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    pub fn with_open_mode(mut self, open_mode: LogOpenMode) -> Self {
        self.open_mode = open_mode;
        self
    }

    pub fn with_identity_mode(mut self, identity_mode: LogIdentityMode) -> Self {
        self.identity_mode = identity_mode;
        self
    }

    pub fn with_boot_id(mut self, boot_id: Uuid) -> Self {
        self.boot_id = Some(boot_id);
        self
    }

    pub fn with_strict_systemd_naming(mut self, strict_systemd_naming: bool) -> Self {
        self.strict_systemd_naming = strict_systemd_naming;
        self
    }

    pub fn with_live_publish_every_entries(mut self, entries: u64) -> Self {
        self.live_publish_every_entries = entries;
        self
    }

    /// Sets the realtime floor for a fresh chain; see
    /// [`Config::fresh_realtime_seed_usec`].
    pub fn with_fresh_realtime_seed_usec(mut self, seed: u64) -> Self {
        self.fresh_realtime_seed_usec = Some(seed);
        self
    }

    pub fn with_field_name_policy(mut self, policy: FieldNamePolicy) -> Self {
        self.field_name_policy = policy;
        self
    }

    pub fn with_file_mode(mut self, mode: u32) -> Self {
        assert!(
            mode <= 0o777,
            "journal file mode must contain only permission bits"
        );
        self.file_mode = mode;
        self
    }

    pub fn with_sync_on_archive(mut self, sync_on_archive: bool) -> Self {
        self.sync_on_archive = sync_on_archive;
        self
    }
}
