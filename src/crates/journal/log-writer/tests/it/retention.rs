// SPDX-License-Identifier: GPL-3.0-or-later
//! Which files a log deletes, and when.

use crate::support::*;

#[test]
fn test_strict_systemd_retention_protects_current_file_by_size() {
    let dir = TempDir::new().unwrap();

    let config = test_config()
        .with_strict_systemd_naming(true)
        .with_rotation_policy(RotationPolicy::default().with_number_of_entries(1))
        .with_retention_policy(RetentionPolicy::default().with_size_of_journal_files(1));

    let mut log = Log::new(dir.path(), config).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=strict retention 0"]).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=strict retention 1"]).unwrap();
    log.sync().unwrap();

    let paths = journal_file_paths(&dir);
    assert_eq!(
        paths.len(),
        1,
        "strict retention must protect the post-rotation current file"
    );
    assert_eq!(paths[0].file_name().unwrap(), "system.journal");
}

#[test]
fn test_retention_by_total_size() {
    let dir = TempDir::new().unwrap();
    // The data of one file is larger than this, so only the current file stays.
    let config = test_config()
        .with_rotation_policy(RotationPolicy::default().with_number_of_entries(5))
        .with_retention_policy(RetentionPolicy::default().with_size_of_journal_files(12 * 1024));
    let mut log = Log::new(dir.path(), config).unwrap();

    for i in 0..20 {
        let message = format!("MESSAGE=Entry {i}");
        write_test_entry(&mut log, &[message.as_bytes(), b"PRIORITY=6"]).unwrap();
    }
    log.sync().unwrap();

    assert_eq!(count_journal_files(&dir), 1);
    let kept: Vec<_> = all_entries(&dir)
        .iter()
        .map(|entry| entry.field("MESSAGE").unwrap().to_string())
        .collect();
    let newest: Vec<_> = (15..20).map(|i| format!("Entry {i}")).collect();
    assert_eq!(kept, newest);
}

#[test]
fn test_enforce_retention_deletes_files_by_age_without_append() {
    let dir = TempDir::new().unwrap();
    let config =
        test_config().with_rotation_policy(RotationPolicy::default().with_number_of_entries(1));

    let mut first = Log::new(dir.path(), config).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=age retention 0"]).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=age retention 1"]).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=age retention 2"]).unwrap();
    first.close().unwrap();
    assert_eq!(count_journal_files(&dir), 3);
    std::thread::sleep(std::time::Duration::from_millis(2));

    let retained_config = test_config().with_retention_policy(
        RetentionPolicy::default()
            .with_duration_of_journal_files(std::time::Duration::from_micros(1)),
    );
    let mut retained = Log::new(dir.path(), retained_config).unwrap();
    assert_eq!(
        count_journal_files(&dir),
        3,
        "construction must not enforce age retention"
    );
    retained.enforce_retention().unwrap();
    assert_eq!(
        count_journal_files(&dir),
        0,
        "explicit age retention should delete expired archived files"
    );
}

#[test]
fn test_lazy_retention_runs_on_first_open() {
    let dir = TempDir::new().unwrap();
    let config =
        test_config().with_rotation_policy(RotationPolicy::default().with_number_of_entries(1));

    let mut first = Log::new(dir.path(), config).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=construction retention 0"]).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=construction retention 1"]).unwrap();
    first.close().unwrap();
    let before = journal_file_paths(&dir);
    assert_eq!(before.len(), 2);

    let observer = Arc::new(Events::default());
    let retained_config = test_config()
        .with_retention_policy(RetentionPolicy::default().with_number_of_journal_files(1));
    let mut retained =
        Log::new_with_lifecycle_observer(dir.path(), retained_config, observer.clone()).unwrap();
    assert_eq!(
        journal_file_paths(&dir),
        before,
        "lazy construction must not enforce retention before the writer opens"
    );

    write_test_entry(
        &mut retained,
        &[
            b"MESSAGE=construction retention open",
            b"TEST_ID=rust-retention-on-open",
        ],
    )
    .unwrap();
    let active_path = PathBuf::from(retained.active_file().expect("active after append").path());
    assert_eq!(
        journal_file_paths(&dir),
        vec![active_path.clone()],
        "first lazy open should enforce retention and keep only the active file"
    );
    verify_journalctl_file(&active_path);
    let found = journalctl_count(
        retained.journal_directory(),
        "TEST_ID=rust-retention-on-open",
    );
    assert!(found.is_none_or(|count| count == 1), "{found:?}");
    let events = observer.seen();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, LogLifecycleEvent::RetainedDeleted { .. })),
        "first lazy open should report retention deletion"
    );
}

#[test]
fn test_eager_retention_runs_on_open_for_all_policies() {
    for (name, retention, use_artifacts) in [
        (
            "files",
            RetentionPolicy::default().with_number_of_journal_files(1),
            false,
        ),
        (
            "bytes",
            RetentionPolicy::default().with_size_of_journal_files(1),
            true,
        ),
        (
            "age",
            RetentionPolicy::default()
                .with_duration_of_journal_files(std::time::Duration::from_micros(1)),
            false,
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let config =
            test_config().with_rotation_policy(RotationPolicy::default().with_number_of_entries(1));

        let mut first = Log::new(dir.path(), config).unwrap();
        for i in 0..3 {
            let message = format!("MESSAGE=open retention {name} {i}");
            write_test_entry(&mut first, &[message.as_bytes()]).unwrap();
        }
        first.close().unwrap();
        assert_eq!(count_journal_files(&dir), 3);
        std::thread::sleep(std::time::Duration::from_millis(2));

        let observer = Arc::new(Events::default());
        let retained_config = test_config()
            .with_open_mode(LogOpenMode::Eager)
            .with_retention_policy(retention);
        let sizer = Arc::new(FixedArtifactSizer::default());
        let retained = if use_artifacts {
            Log::new_with_hooks(
                dir.path(),
                retained_config,
                Some(observer.clone()),
                Some(sizer.clone()),
            )
        } else {
            Log::new_with_lifecycle_observer(dir.path(), retained_config, observer.clone())
        }
        .unwrap();
        let active_path = retained
            .active_path()
            .expect("eager active path after construction")
            .to_path_buf();
        assert_eq!(
            journal_file_paths(&dir),
            vec![active_path.clone()],
            "eager open retention should keep only the active file for {name}"
        );
        verify_journalctl_file(&active_path);
        let events = observer.seen();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, LogLifecycleEvent::Created { reason, .. } if *reason == LogLifecycleReason::EagerOpen)),
            "eager open should report active creation for {name}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, LogLifecycleEvent::RetainedDeleted { .. })),
            "eager open should report retention deletion for {name}"
        );
        if use_artifacts {
            assert!(
                !sizer.calls.lock().expect("lock artifact calls").is_empty(),
                "artifact sizer should be called during open-time byte retention"
            );
        }
    }
}

#[test]
fn test_enforce_retention_protects_active_file_by_age() {
    let dir = TempDir::new().unwrap();
    let config =
        test_config().with_rotation_policy(RotationPolicy::default().with_number_of_entries(1));

    let mut first = Log::new(dir.path(), config).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=age active retention 0"]).unwrap();
    write_test_entry(&mut first, &[b"MESSAGE=age active retention 1"]).unwrap();
    first.close().unwrap();
    assert_eq!(count_journal_files(&dir), 2);
    std::thread::sleep(std::time::Duration::from_millis(2));

    let retained_config = test_config().with_retention_policy(
        RetentionPolicy::default()
            .with_duration_of_journal_files(std::time::Duration::from_micros(1)),
    );
    let mut retained = Log::new(dir.path(), retained_config).unwrap();
    write_test_entry(&mut retained, &[b"MESSAGE=age protected active"]).unwrap();
    let active_path = retained
        .active_file()
        .expect("active file after append")
        .path();
    let active_path = PathBuf::from(active_path);
    std::thread::sleep(std::time::Duration::from_millis(2));

    retained.enforce_retention().unwrap();
    let paths = journal_file_paths(&dir);
    assert_eq!(
        paths,
        vec![active_path.clone()],
        "age retention must delete expired archives but keep the active file"
    );
    assert!(active_path.exists());
    retained.close().unwrap();
}

#[test]
fn test_retention_by_file_count() {
    // (entries per file, files kept, entries written)
    for (per_file, kept, written) in [(3, 2, 10), (1, 1, 3)] {
        let dir = TempDir::new().unwrap();
        let config = test_config()
            .with_rotation_policy(RotationPolicy::default().with_number_of_entries(per_file))
            .with_retention_policy(RetentionPolicy::default().with_number_of_journal_files(kept));

        let mut log = Log::new(dir.path(), config).unwrap();
        for i in 0..written {
            let message = format!("MESSAGE=Entry {i}");
            write_test_entry(&mut log, &[message.as_bytes()]).unwrap();
        }
        log.sync().unwrap();

        assert_eq!(
            count_journal_files(&dir),
            kept,
            "the current file counts: {per_file} entries in a file, {written} written"
        );
    }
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
