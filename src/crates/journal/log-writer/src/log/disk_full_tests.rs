//! What a log does when the disk is full.

use super::*;
use std::io::ErrorKind;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Default)]
struct Events(Mutex<Vec<LogLifecycleEvent>>);

impl LogLifecycleObserver for Events {
    fn on_event(&self, event: &LogLifecycleEvent) {
        if let LogLifecycleEvent::Archived { archived, .. }
        | LogLifecycleEvent::Rotated { archived, .. } = event
        {
            assert!(
                Path::new(archived.path()).is_file(),
                "missing archive at {event:?}"
            );
        }
        self.0.lock().unwrap().push(event.clone());
    }
}

impl Events {
    fn take(&self) -> Vec<LogLifecycleEvent> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

fn config(rotation: RotationPolicy, retention: RetentionPolicy) -> Config {
    Config::new(
        journal_registry::Origin {
            machine_id: Some(uuid::Uuid::from_bytes([1; 16])),
            namespace: None,
            source: journal_registry::Source::System,
        },
        rotation,
        retention,
    )
    .with_boot_id(uuid::Uuid::from_bytes([2; 16]))
    // The clock of a new log otherwise starts now, after the entries here.
    .with_fresh_realtime_seed_usec(1)
}

fn now_usec() -> u64 {
    Microseconds::now().get()
}

fn append(log: &mut Log, fields: &[&[u8]], realtime: u64, monotonic: u64) -> Result<()> {
    log.write_entry_with_timestamps(
        fields,
        EntryTimestamps::default()
            .with_entry_realtime_usec(realtime)
            .with_entry_monotonic_usec(monotonic),
    )
}

fn assert_disk_full(log: &Log, result: Result<()>) {
    let kind = match result.expect_err("succeeded on a full disk") {
        WriterError::Io(error) | WriterError::Journal(JournalError::Io(error)) => error.kind(),
        error => panic!("error = {error:?}, want a full disk"),
    };
    assert_eq!(kind, ErrorKind::StorageFull);
    assert!(!log.is_poisoned());
}

/// Path, entries and tail sequence number of every journal file, in order.
fn stored_files(directory: &Path) -> Vec<(PathBuf, u64, u64)> {
    let mut files: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "journal"))
        .map(|path| {
            let journal =
                JournalFile::<journal_core::file::Mmap>::open_path(&path, 1 << 20).unwrap();
            let mut offsets = Vec::new();
            journal.entry_offsets(&mut offsets).unwrap();
            let header = journal.journal_header_ref();
            assert_eq!(offsets.len() as u64, header.n_entries);
            (path, header.n_entries, header.tail_entry_seqnum)
        })
        .collect();
    files.sort_by_key(|file| file.2);
    files
}

#[test]
fn log_records_again_after_a_full_disk() {
    let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
    for (strict, root) in [(false, false), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Events::default());
        let config = config(
            RotationPolicy::default().with_number_of_entries(2),
            RetentionPolicy::default(),
        )
        .with_strict_systemd_naming(strict)
        .with_root_retention(root);
        let mut log = Log::new_with_lifecycle_observer(dir.path(), config, events.clone()).unwrap();
        let base = now_usec();
        let write = |log: &mut Log, i: u64| append(log, &[b"MESSAGE=entry"], base + i, i);

        log.injected_create_failures = 2;
        let result = write(&mut log, 1);
        assert_disk_full(&log, result);
        assert!(stored_files(log.journal_directory()).is_empty());
        for i in 1..=2 {
            write(&mut log, i).unwrap();
        }
        let first = log.active_path().unwrap().to_path_buf();

        events.take();
        // Every write tries twice: before and after retention.
        log.injected_create_failures = 4;
        for _ in 0..2 {
            let result = write(&mut log, 3);
            assert_disk_full(&log, result);
            assert!(log.active_path().is_none());
        }
        let seen = events.take();
        let [
            LogLifecycleEvent::Archived {
                archived,
                reason: LogLifecycleReason::Rotation,
            },
        ] = seen.as_slice()
        else {
            panic!("strict={strict} root={root}: events = {seen:?}, want one archived file");
        };
        assert!(strict || Path::new(archived.path()) == first);

        for i in 3..=4 {
            write(&mut log, i).unwrap();
        }
        let directory = log.journal_directory().to_path_buf();
        log.close_without_retention().unwrap();
        let files: Vec<_> = stored_files(&directory)
            .into_iter()
            .map(|(_, entries, tail)| (entries, tail))
            .collect();
        assert_eq!(files, [(2, 2), (2, 4)], "strict={strict} root={root}");
    }
}

/// The files that retention is about to delete can hold the space that the
/// next file needs.
#[test]
fn log_applies_retention_before_giving_up_on_space() {
    let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
    for root in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Events::default());
        let config = |retention| {
            config(
                RotationPolicy::default().with_number_of_entries(1),
                retention,
            )
            .with_strict_systemd_naming(true)
            .with_root_retention(root)
        };
        let mut log = Log::new(dir.path(), config(RetentionPolicy::default())).unwrap();
        let expired = now_usec() - 2 * 3_600_000_000;
        for i in 1..=2 {
            append(&mut log, &[b"MESSAGE=old"], expired + i, i).unwrap();
        }
        let directory = log.journal_directory().to_path_buf();
        log.close_without_retention().unwrap();
        assert_eq!(stored_files(&directory).len(), 2);

        let retention =
            RetentionPolicy::default().with_duration_of_journal_files(Duration::from_secs(3600));
        let mut log =
            Log::new_with_lifecycle_observer(dir.path(), config(retention), events.clone())
                .unwrap();
        log.injected_create_failures = 1;
        append(&mut log, &[b"MESSAGE=new"], now_usec(), 3).unwrap();
        let seen = events.take();
        assert!(
            matches!(
                seen.as_slice(),
                [
                    LogLifecycleEvent::RetainedDeleted { files },
                    LogLifecycleEvent::Created { .. }
                ] if files.len() == 2
            ),
            "root={root}: {seen:?}"
        );
        log.close().unwrap();
        assert_eq!(
            stored_files(&directory)
                .into_iter()
                .map(|(_, entries, tail)| (entries, tail))
                .collect::<Vec<_>>(),
            [(1, 3)],
            "root={root}"
        );
    }
}

/// A path that a failed creation did not free must not be truncated by the
/// next write.
#[test]
fn log_stops_when_a_failed_creation_leaves_something_behind() {
    let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::new(
        dir.path(),
        config(RotationPolicy::default(), RetentionPolicy::default())
            .with_strict_systemd_naming(true),
    )
    .unwrap();
    let blocker = log.journal_directory().join("system.journal");
    std::fs::create_dir(&blocker).unwrap();
    append(&mut log, &[b"MESSAGE=blocked"], 1_000_000, 1).unwrap_err();
    assert!(log.is_poisoned());
    assert!(blocker.is_dir());
}

/// Set JOURNAL_SMALL_FS to an empty directory on a small file system that
/// may be filled, such as a 24 MiB tmpfs. Not for copy-on-write file systems:
/// they need new blocks to rewrite old ones.
#[test]
fn log_on_a_real_full_file_system() {
    let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
    use std::io::Write;

    let Some(root) = std::env::var_os("JOURNAL_SMALL_FS").map(PathBuf::from) else {
        eprintln!("JOURNAL_SMALL_FS is not set");
        return;
    };
    let ballast = root.join("ballast");
    let fill = || {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&ballast)
            .unwrap();
        let mut block = vec![0u8; 1 << 20];
        while !block.is_empty() {
            if file.write(&block).is_err() {
                block.truncate(block.len() / 2);
            }
        }
        let _ = file.sync_all();
    };
    let mut log = Log::new(
        &root.join("logs"),
        config(RotationPolicy::default(), RetentionPolicy::default())
            .with_strict_systemd_naming(true)
            .with_root_retention(true),
    )
    .unwrap();
    let mut stored = 0u64;
    let mut write = |log: &mut Log| {
        let unique = format!("UNIQUE={stored:0400}");
        let fields = [b"SHARED=value".as_slice(), unique.as_bytes()];
        append(log, &fields, 1_700_000_000_000_000 + stored, stored + 1).map(|()| {
            stored += 1;
            stored
        })
    };
    for _ in 0..2 {
        write(&mut log).unwrap();
        fill();
        let refused = loop {
            if let Err(error) = write(&mut log) {
                break error;
            }
        };
        assert_disk_full(&log, Err(refused));
        let result = write(&mut log).map(|_| ());
        assert_disk_full(&log, result);
        std::fs::remove_file(&ballast).unwrap();
    }
    let mut total = 0;
    for _ in 0..100 {
        total = write(&mut log).unwrap();
    }
    let directory = log.journal_directory().to_path_buf();
    log.close().unwrap();
    let files = stored_files(&directory);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].1, total);
}

#[test]
fn array_growth_keeps_history_within_budget() {
    let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
    const MIB: u64 = 1 << 20;
    for compact in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let config = config(
            RotationPolicy::default().with_size_of_journal_file(28 * MIB),
            RetentionPolicy::default().with_size_of_journal_files(32 * MIB),
        )
        .with_compact(compact)
        .with_strict_systemd_naming(true)
        .with_root_retention(true);
        let mut log = Log::new(dir.path(), config).unwrap();
        for i in 1..=6 {
            // The global array grows on row five and both DATA arrays on row six.
            let mut field = b"MESSAGE=".to_vec();
            field.resize(8 + if i == 5 { 20 << 20 } else { 20 }, b'a' + i as u8);
            append(
                &mut log,
                &[b"ONE=same", b"TWO=same", &field],
                1_700_000_000_000_000 + i,
                i,
            )
            .unwrap();
            if i >= 5 {
                assert_eq!(
                    std::fs::metadata(log.active_path().unwrap()).unwrap().len(),
                    24 * MIB,
                    "compact={compact} row={i}"
                );
            }
        }
        let directory = log.journal_directory().to_path_buf();
        log.close().unwrap();
        assert!(matches!(stored_files(&directory).as_slice(), [(_, 6, 6)]));
    }
}

#[test]
fn rotation_reports_archive_before_retry_retention() {
    let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
    for (strict, root) in [(false, false), (true, false), (true, true)] {
        for failures in [1, 2] {
            let dir = tempfile::tempdir().unwrap();
            let events = Arc::new(Events::default());
            let config = config(
                RotationPolicy::default().with_number_of_entries(1),
                RetentionPolicy::default()
                    .with_duration_of_journal_files(Duration::from_secs(3600)),
            )
            .with_strict_systemd_naming(strict)
            .with_root_retention(root);
            let mut log =
                Log::new_with_lifecycle_observer(dir.path(), config, events.clone()).unwrap();
            append(
                &mut log,
                &[b"MESSAGE=first"],
                now_usec() - 2 * 3_600_000_000,
                1,
            )
            .unwrap();
            events.take();
            log.injected_create_failures = failures;
            let result = append(&mut log, &[b"MESSAGE=next"], now_usec(), 2);
            let seen = events.take();
            let [
                LogLifecycleEvent::Archived {
                    archived,
                    reason: LogLifecycleReason::Rotation,
                },
                LogLifecycleEvent::RetainedDeleted { files },
                rest @ ..,
            ] = seen.as_slice()
            else {
                panic!("strict={strict} root={root} failures={failures}: {seen:?}");
            };
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path(), archived.path());
            if failures == 2 {
                assert_disk_full(&log, result);
                assert!(log.active_path().is_none() && rest.is_empty());
            } else {
                result.unwrap();
                assert!(
                    matches!(rest, [LogLifecycleEvent::Created { active, reason:LogLifecycleReason::Rotation }] if Path::new(active.path()) == log.active_path().unwrap())
                );
                assert!(matches!(
                    stored_files(log.journal_directory()).as_slice(),
                    [(_, 1, 2)]
                ));
            }
            log.close_without_retention().unwrap();
        }
    }
}

#[test]
fn rotation_reports_archive_when_successor_is_unsafe_to_retry() {
    let _guard = super::tests::ARCHIVE_SYNC_TEST_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let events = Arc::new(Events::default());
    let config = config(
        RotationPolicy::default().with_number_of_entries(1),
        RetentionPolicy::default().with_duration_of_journal_files(Duration::from_secs(3600)),
    );
    let mut log = Log::new_with_lifecycle_observer(dir.path(), config, events.clone()).unwrap();
    append(
        &mut log,
        &[b"MESSAGE=first"],
        now_usec() - 2 * 3_600_000_000,
        1,
    )
    .unwrap();
    events.take();
    let realtime = now_usec();
    let blocker = log.journal_directory().join(format!(
        "system@{}-{:016x}-{realtime:016x}.journal",
        log.seqnum_id.simple(),
        2
    ));
    std::fs::create_dir(&blocker).unwrap();
    append(&mut log, &[b"MESSAGE=blocked"], realtime, 2).unwrap_err();
    assert!(log.is_poisoned());
    assert!(blocker.is_dir());
    let seen = events.take();
    assert!(matches!(
        seen.as_slice(),
        [LogLifecycleEvent::Archived {
            reason: LogLifecycleReason::Rotation,
            ..
        }]
    ));
}
