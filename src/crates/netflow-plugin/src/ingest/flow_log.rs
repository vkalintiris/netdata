//! What the plugin does when a flow journal cannot be written.

use journal_core::JournalError;
use journal_log_writer::{
    Config, Log, LogArtifactSizer, LogLifecycleObserver, Result, WriterError,
};
use std::io::ErrorKind;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A full disk refuses every entry, and each attempt costs a failed allocation.
const FULL_DISK_PAUSE: Duration = Duration::from_secs(1);
/// Each restart starts a new file, so a second one has to wait.
const RESTART_INTERVAL: Duration = Duration::from_secs(10);
const WARNING_INTERVAL: Duration = Duration::from_secs(10);

pub(crate) struct FlowLog {
    log: Log,
    paused_until: Option<Instant>,
    next_restart: Option<Instant>,
    next_warning: Option<Instant>,
    lost_entries: u64,
}

impl FlowLog {
    pub(super) fn open(
        directory: &Path,
        config: Config,
        observer: Option<Arc<dyn LogLifecycleObserver>>,
        sizer: Option<Arc<dyn LogArtifactSizer>>,
    ) -> Result<Self> {
        Log::new_with_hooks(directory, config, observer, sizer).map(Self::new)
    }

    pub(super) fn new(log: Log) -> Self {
        Self {
            log,
            paused_until: None,
            next_restart: None,
            next_warning: None,
            lost_entries: 0,
        }
    }

    /// Writes one entry, and returns whether the journal has it.
    pub(super) fn write(&mut self, write: impl FnOnce(&mut Log) -> Result<()>) -> bool {
        if let Some(until) = self.paused_until {
            if Instant::now() < until {
                self.lost_entries += 1;
                return false;
            }
            self.paused_until = None;
        }
        match write(&mut self.log) {
            Ok(()) => {
                if self.lost_entries > 0 {
                    tracing::info!(
                        "journal {} is written again; {} entries were lost",
                        self.log.journal_directory().display(),
                        self.lost_entries
                    );
                    self.lost_entries = 0;
                    self.next_warning = None;
                }
                true
            }
            Err(err) => {
                self.failed(&err);
                false
            }
        }
    }

    fn failed(&mut self, err: &WriterError) {
        let now = Instant::now();
        self.lost_entries += 1;
        if self.next_warning.is_none_or(|at| at <= now) {
            self.next_warning = Some(now + WARNING_INTERVAL);
            tracing::warn!(
                "journal write failed in {}: {} ({} entries lost)",
                self.log.journal_directory().display(),
                err,
                self.lost_entries
            );
        }
        if self.log.is_poisoned() {
            // The entry can be half written, and this writer refuses all the next ones.
            if let Some(at) = self.next_restart.filter(|at| *at > now) {
                self.paused_until = Some(at);
                return;
            }
            self.next_restart = Some(now + RESTART_INTERVAL);
            if let Err(err) = self.log.restart() {
                self.paused_until = self.next_restart;
                tracing::error!(
                    "cannot start a new journal file in {}: {}",
                    self.log.journal_directory().display(),
                    err
                );
            }
        } else if is_full_disk(err) {
            self.paused_until = Some(now + FULL_DISK_PAUSE);
        }
    }
}

fn is_full_disk(err: &WriterError) -> bool {
    let (WriterError::Io(err) | WriterError::Journal(JournalError::Io(err))) = err else {
        return false;
    };
    matches!(
        err.kind(),
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded
    )
}

impl Deref for FlowLog {
    type Target = Log;

    fn deref(&self) -> &Log {
        &self.log
    }
}

impl DerefMut for FlowLog {
    fn deref_mut(&mut self) -> &mut Log {
        &mut self.log
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use journal_log_writer::{EntryTimestamps, RetentionPolicy, RotationPolicy};
    use journal_registry::{Origin, Source};
    use std::fs;
    use std::os::unix::fs::FileExt;

    fn open(dir: &std::path::Path) -> FlowLog {
        let origin = Origin {
            machine_id: Some(uuid::Uuid::from_bytes([1; 16])),
            namespace: None,
            source: Source::System,
        };
        let config = Config::new(
            origin,
            RotationPolicy::default(),
            RetentionPolicy::default(),
        );
        let config = config.with_boot_id(uuid::Uuid::from_bytes([2; 16]));
        FlowLog::new(Log::new(dir, config).unwrap())
    }

    fn put(log: &mut Log) -> Result<()> {
        let timestamps = EntryTimestamps::default().with_entry_monotonic_usec(1);
        log.write_entry_with_timestamps(&[b"PROTOCOL=6"], timestamps)
    }

    #[test]
    fn a_full_disk_is_not_tried_for_every_entry() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = open(dir.path());
        let mut attempts = 0;
        for _ in 0..100 {
            assert!(!log.write(|_| {
                attempts += 1;
                Err(JournalError::Io(ErrorKind::StorageFull.into()).into())
            }));
        }
        assert_eq!((attempts, log.lost_entries), (1, 100));
        log.paused_until = Some(Instant::now());
        assert!(log.write(put));
        assert_eq!(log.lost_entries, 0);
        // One entry that cannot be written says nothing about the next one.
        assert!(!log.write(|_| Err(WriterError::EmptyEntry)));
        assert!(log.write(put));
    }

    #[test]
    fn a_damaged_active_file_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = open(dir.path());
        assert!(log.write(put));
        let damage = |log: &FlowLog| {
            let path = log.active_path().unwrap().to_path_buf();
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            // Lose every page after the header.
            let lost = vec![0; file.metadata().unwrap().len() as usize - 4096];
            file.write_all_at(&lost, 4096).unwrap();
            path
        };
        let damaged = damage(&log);
        assert!(!log.write(put));
        assert!(!log.is_poisoned());
        assert!(log.write(put));
        assert_ne!(log.active_path().unwrap(), damaged);
        assert_eq!(fs::read(&damaged).unwrap()[16], 2, "closed");

        // A second failure at once must not start a file for every entry.
        let damaged = damage(&log);
        for _ in 0..10 {
            assert!(!log.write(put));
        }
        assert_eq!(log.active_path().unwrap(), damaged);
        log.paused_until = Some(Instant::now());
        log.next_restart = None;
        assert!(!log.write(put));
        assert!(log.write(put));
    }
}
