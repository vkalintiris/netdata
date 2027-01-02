use super::*;

#[test]
fn test_lifecycle_observer_reports_rotation_and_retention_deletion() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let config = Config::new(
        Origin {
            machine_id: Some(test_machine_id()),
            namespace: None,
            source: journal_registry::Source::System,
        },
        RotationPolicy::default().with_number_of_entries(1),
        RetentionPolicy::default().with_number_of_journal_files(1),
    )
    .with_boot_id(test_boot_id());
    let observer = Arc::new(RecordingObserver::default());
    let mut log = Log::new(dir.path(), config)
        .expect("create log")
        .with_lifecycle_observer(observer.clone());

    write_test_entry(&mut log, &[b"MESSAGE=one"]).expect("write first entry");
    write_test_entry(&mut log, &[b"MESSAGE=two"]).expect("write second entry");
    write_test_entry(&mut log, &[b"MESSAGE=three"]).expect("write third entry");

    let events = observer
        .events
        .lock()
        .expect("lock observer events")
        .clone();
    let rotation_count = events
        .iter()
        .filter(|event| matches!(event, LogLifecycleEvent::Rotated { .. }))
        .count();
    let deleted_files = events
        .iter()
        .find_map(|event| match event {
            LogLifecycleEvent::RetainedDeleted { files } => Some(files.clone()),
            _ => None,
        })
        .unwrap_or_default();

    assert_eq!(
        rotation_count, 2,
        "expected two rotations after three writes"
    );
    assert_eq!(deleted_files.len(), 1, "expected one retained deletion");
    assert!(
        !Path::new(deleted_files[0].path()).exists(),
        "retained file should be gone from disk: {}",
        deleted_files[0].path()
    );
}

#[test]
fn test_artifact_sizer_contributes_to_retention_bytes() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let config = Config::new(
        Origin {
            machine_id: Some(test_machine_id()),
            namespace: None,
            source: journal_registry::Source::System,
        },
        RotationPolicy::default().with_number_of_entries(1),
        RetentionPolicy::default().with_size_of_journal_files(1),
    )
    .with_boot_id(test_boot_id());
    let observer = Arc::new(RecordingObserver::default());
    let sizer = Arc::new(FixedArtifactSizer::default());
    let mut log = Log::new(dir.path(), config)
        .expect("create log")
        .with_lifecycle_observer(observer.clone())
        .with_artifact_sizer(sizer.clone());

    write_test_entry(&mut log, &[b"MESSAGE=artifact-retention-0"]).expect("write first entry");
    write_test_entry(&mut log, &[b"MESSAGE=artifact-retention-1"]).expect("write second entry");

    assert!(
        !sizer.calls.lock().expect("lock artifact calls").is_empty(),
        "artifact sizer should be consulted during retention"
    );
    let events = observer.events.lock().expect("lock observer events");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LogLifecycleEvent::Created { .. })),
        "first append should report active creation"
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LogLifecycleEvent::Rotated { .. })),
        "second append should rotate"
    );
    let deleted = events
        .iter()
        .find_map(|event| match event {
            LogLifecycleEvent::RetainedDeleted { files } => Some(files),
            _ => None,
        })
        .expect("artifact-inclusive retention should delete old archive");
    assert_eq!(deleted.len(), 1);
}

#[test]
fn test_lifecycle_observer_reports_missing_retention_deletions() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let config = Config::new(
        Origin {
            machine_id: Some(test_machine_id()),
            namespace: None,
            source: journal_registry::Source::System,
        },
        RotationPolicy::default().with_number_of_entries(1),
        RetentionPolicy::default().with_number_of_journal_files(1),
    )
    .with_boot_id(test_boot_id());
    let observer = Arc::new(RecordingObserver::default());
    let mut log = Log::new(dir.path(), config)
        .expect("create log")
        .with_lifecycle_observer(observer.clone());

    write_test_entry(&mut log, &[b"MESSAGE=one"]).expect("write first entry");
    write_test_entry(&mut log, &[b"MESSAGE=two"]).expect("write second entry");

    let archived_path = journal_file_paths(&dir)
        .into_iter()
        .find(|path| path.to_string_lossy().contains('@'))
        .expect("archived path after first rotation");
    fs::remove_file(&archived_path).expect("remove archived file before retention");

    write_test_entry(&mut log, &[b"MESSAGE=three"]).expect("write third entry");

    let events = observer.events.lock().expect("lock observer events");
    let retained = events
        .iter()
        .filter_map(|event| match event {
            LogLifecycleEvent::RetainedDeleted { files } => Some(files),
            _ => None,
        })
        .flatten()
        .collect::<Vec<_>>();

    assert!(
        retained
            .iter()
            .any(|file| Path::new(file.path()) == archived_path),
        "files removed from chain/accounting must still be reported for retention follow-up"
    );
}

/// A kill can stop the writer between any two writes to the file. The numbers in the header then
/// disagree with each other, or the next object is already linked but not yet counted.
#[test]
fn a_kill_inside_an_entry_does_not_stop_the_next_writer() {
    type Patch = fn(&mut Vec<u8>);
    let u64_at = |b: &[u8], at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    let cases: [(&str, Patch); 3] = [
        ("healthy header", |_| {}),
        ("objects not counted", |bytes| {
            let objects = u64::from_le_bytes(bytes[144..152].try_into().unwrap());
            bytes[208..216].copy_from_slice(&objects.to_le_bytes()); // n_data
        }),
        ("object after the last one", |bytes| {
            let tail = u64::from_le_bytes(bytes[136..144].try_into().unwrap()) as usize;
            let size = u64::from_le_bytes(bytes[tail + 8..tail + 16].try_into().unwrap());
            let next = tail + (size as usize).div_ceil(8) * 8;
            bytes[next..next + 8].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]);
            bytes[next + 8..next + 16].copy_from_slice(&80u64.to_le_bytes());
        }),
    ];
    for (name, patch) in cases {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Log::new(dir.path(), test_config()).unwrap();
        for _ in 0..3 {
            write_test_entry(&mut log, &[b"MESSAGE=before"]).unwrap();
        }
        let crashed = log.active_path().unwrap().to_path_buf();
        std::mem::forget(log);
        let mut bytes = fs::read(&crashed).unwrap();
        patch(&mut bytes);
        fs::write(&crashed, &bytes).unwrap();

        let observer = Arc::new(RecordingObserver::default());
        let mut log =
            Log::new_with_lifecycle_observer(dir.path(), test_config(), observer.clone()).unwrap();
        let events = std::mem::take(&mut *observer.events.lock().unwrap());
        assert!(
            matches!(
                &events[..],
                [LogLifecycleEvent::Archived { archived, reason: LogLifecycleReason::Recovery }]
                    if Path::new(archived.path()) == crashed
            ),
            "{name}: {events:?}"
        );
        write_test_entry(&mut log, &[b"MESSAGE=after"]).unwrap();
        let active = log.active_path().unwrap().to_path_buf();
        assert_ne!(active, crashed, "{name}");
        log.close().unwrap();

        bytes[16] = JournalState::Archived as u8;
        assert_eq!(fs::read(&crashed).unwrap(), bytes, "{name}");
        let first_seqnum = u64_at(&fs::read(&active).unwrap(), 168);
        assert_eq!(first_seqnum, 4, "{name}");
    }
}

#[test]
fn two_writers_of_one_directory_do_not_write_to_one_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=first"]).unwrap();
    let mut second = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut second, &[b"MESSAGE=second"]).unwrap();
    assert_ne!(first.active_path(), second.active_path());
    write_test_entry(&mut first, &[b"MESSAGE=first"]).unwrap();
    write_test_entry(&mut second, &[b"MESSAGE=second"]).unwrap();
    first.close().unwrap();
    second.close().unwrap();
    for path in journal_file_paths(&dir) {
        verify_journalctl_file(&path);
    }
}

#[test]
fn startup_reports_a_crashed_file_before_it_closes_it() {
    struct StateObserver(Mutex<Vec<u8>>);
    impl LogLifecycleObserver for StateObserver {
        fn on_event(&self, event: &LogLifecycleEvent) {
            if let LogLifecycleEvent::Archived { archived, .. } = event {
                let state = fs::read(archived.path()).unwrap()[16];
                self.0.lock().unwrap().push(state);
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=before"]).unwrap();
    let crashed = log.active_path().unwrap().to_path_buf();
    std::mem::forget(log);
    let observer = Arc::new(StateObserver(Mutex::default()));
    Log::new_with_lifecycle_observer(dir.path(), test_config(), observer.clone()).unwrap();
    assert_eq!(*observer.0.lock().unwrap(), [JournalState::Online as u8]);
    assert_eq!(
        fs::read(&crashed).unwrap()[16],
        JournalState::Archived as u8
    );
}

#[cfg(target_os = "linux")]
#[test]
fn retention_counts_the_space_that_crashed_files_took_ahead() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::tempdir().unwrap();
    let used = |path: &Path| fs::metadata(path).unwrap().blocks() * 512;
    let mut last = 0;
    for _ in 0..4 {
        let mut log = Log::new(dir.path(), test_config()).unwrap();
        write_test_entry(&mut log, &[b"MESSAGE=before"]).unwrap();
        last = used(log.active_path().unwrap());
        std::mem::forget(log);
    }
    let limit = last * 5 / 2;
    let retention = RetentionPolicy::default().with_size_of_journal_files(limit);
    let mut config = test_config();
    config.retention_policy = retention;
    let mut log = Log::new(dir.path(), config).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=after"]).unwrap();
    log.close().unwrap();
    let total: u64 = journal_file_paths(&dir).iter().map(|path| used(path)).sum();
    assert!(total <= limit, "{total} {limit}");
    assert!(journal_file_paths(&dir).len() > 1);
}

/// An open file does not prove that its writer is gone: two processes can overlap at a restart.
#[test]
fn a_new_writer_does_not_destroy_entries_that_another_one_writes() {
    use std::sync::atomic::{AtomicBool, Ordering};

    for _ in 0..12 {
        let dir = tempfile::tempdir().unwrap();
        let mut first = Log::new(dir.path(), test_config()).unwrap();
        write_test_entry(&mut first, &[b"MESSAGE=first"]).unwrap();
        #[cfg(target_os = "linux")]
        let used = |path: &Path| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(path).unwrap().blocks()
        };
        #[cfg(target_os = "linux")]
        let before = used(first.active_path().unwrap());
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    write_test_entry(&mut first, &[b"MESSAGE=first"]).unwrap();
                }
            });
            std::thread::sleep(std::time::Duration::from_millis(5));
            let second = Log::new(dir.path(), test_config());
            std::thread::sleep(std::time::Duration::from_millis(5));
            stop.store(true, Ordering::Relaxed);
            writer.join().unwrap();
            second.unwrap();
        });
        #[cfg(target_os = "linux")]
        assert!(used(first.active_path().unwrap()) >= before);
        first.close().unwrap();
        for path in journal_file_paths(&dir) {
            verify_journalctl_file(&path);
        }
    }
}

#[cfg(unix)]
#[test]
fn a_crashed_file_that_cannot_be_closed_does_not_stop_the_writer() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=before"]).unwrap();
    let crashed = log.active_path().unwrap().to_path_buf();
    std::mem::forget(log);
    fs::set_permissions(&crashed, fs::Permissions::from_mode(0o400)).unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=after"]).unwrap();
    assert_ne!(log.active_path().unwrap(), crashed);
}

#[test]
fn a_kill_inside_the_first_entry_does_not_stop_a_writer_with_strict_names() {
    let dir = tempfile::tempdir().unwrap();
    let config = || {
        test_config()
            .with_strict_systemd_naming(true)
            .with_open_mode(LogOpenMode::Eager)
    };
    let log = Log::new(dir.path(), config()).unwrap();
    let active = log.active_path().unwrap().to_path_buf();
    std::mem::forget(log);
    let mut bytes = fs::read(&active).unwrap();
    assert_eq!(bytes[152..160], [0; 8], "no entries");
    bytes[208] = 200; // n_data, counted before n_objects
    fs::write(&active, bytes).unwrap();
    let mut log = Log::new(dir.path(), config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=after"]).unwrap();
}
