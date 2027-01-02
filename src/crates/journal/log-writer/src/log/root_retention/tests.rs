// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use std::time::Duration;

fn config() -> Config {
    Config::new(
        journal_registry::Origin {
            machine_id: Some(Uuid::from_bytes([1; 16])),
            namespace: None,
            source: Source::Unknown("history".into()),
        },
        RotationPolicy::default().with_number_of_entries(1),
        RetentionPolicy::default(),
    )
    .with_boot_id(Uuid::from_bytes([2; 16]))
    .with_strict_systemd_naming(true)
    .with_root_retention(true)
}

fn append(log: &mut Log, step: u64) {
    log.write_entry_with_timestamps(
        &[b"MESSAGE=record"],
        EntryTimestamps::default()
            .with_entry_realtime_usec(Microseconds::now().get() + step)
            .with_entry_monotonic_usec(step),
    )
    .unwrap();
}

fn assert_empty_unlink_counted_after_sync_failure(retired: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::new(dir.path(), config().with_open_mode(LogOpenMode::Eager)).unwrap();
    let removed = if retired {
        append(&mut log, 1);
        let mut retired_config = config()
            .with_root_retention(false)
            .with_open_mode(LogOpenMode::Eager);
        retired_config.origin.machine_id = Some(Uuid::from_bytes([3; 16]));
        let mut retired = Log::new(dir.path(), retired_config).unwrap();
        let mut active = retired.active_file.take().unwrap();
        active.journal_file.sync().unwrap();
        let path = PathBuf::from(active.repository_file.path());
        drop(active);
        drop(retired);
        path
    } else {
        log.set_root_retention_policy(
            RetentionPolicy::default().with_size_of_journal_files(8 * 1024 * 1024),
        )
        .unwrap();
        log.active_path().unwrap().to_path_buf()
    };
    let successful = log.last_root_retention_result().unwrap().last_successful_at;
    log.root_faults.empty_sync = true;
    assert!(log.maintain_root_retention(SystemTime::now()).is_err());
    assert!(
        !removed.exists(),
        "unlink must succeed before the injected sync error"
    );
    let result = log.last_root_retention_result().unwrap();
    assert_eq!(
        result.deleted_files, 1,
        "successful unlink must be accounted even when sync fails"
    );
    assert_eq!(result.last_successful_at, successful);
    assert!(result.error.is_some());
    assert!(!result.inventory_valid);
    assert!(!log.is_poisoned());
    log.root_faults.empty_sync = false;
    log.maintain_root_retention(SystemTime::now()).unwrap();
    assert_eq!(log.last_root_retention_result().unwrap().deleted_files, 0);
    append(&mut log, 2);
    log.close_without_retention().unwrap();
}

#[test]
fn live_empty_unlink_is_counted_before_sync_failure() {
    assert_empty_unlink_counted_after_sync_failure(false);
}

#[test]
fn retired_empty_unlink_is_counted_before_sync_failure() {
    assert_empty_unlink_counted_after_sync_failure(true);
}

#[test]
fn safe_unlink_failure_is_stored_and_does_not_fail_automatic_append() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::new(
        dir.path(),
        config().with_retention_policy(RetentionPolicy::default().with_number_of_journal_files(1)),
    )
    .unwrap();
    append(&mut log, 1);
    let successful = log.last_root_retention_result().unwrap().last_successful_at;
    log.root_faults.unlink_after = Some(0);
    append(&mut log, 2);
    let result = log.last_root_retention_result().unwrap();
    assert!(result.error.is_some());
    assert!(result.inventory_valid);
    assert_eq!(result.inventory.files.len(), 2);
    assert_eq!(result.last_successful_at, successful);
    assert!(!log.is_poisoned());
    log.root_faults.unlink_after = None;
    let result = log.maintain_root_retention(SystemTime::now()).unwrap();
    assert_eq!(result.deleted_files, 1);
    assert_eq!(result.inventory.files.len(), 1);
    log.close_without_retention().unwrap();
}

#[test]
fn partial_unlink_and_directory_sync_errors_resample_and_preserve_chain_accounting() {
    for sync_failure in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Log::new(dir.path(), config()).unwrap();
        for step in 1..=3 {
            append(&mut log, step);
        }
        let successful = log.last_root_retention_result().unwrap().last_successful_at;
        log.set_root_retention_policy(RetentionPolicy::default().with_number_of_journal_files(1))
            .unwrap();
        if sync_failure {
            log.root_faults.prune_sync = true;
        } else {
            log.root_faults.unlink_after = Some(1);
        }
        let error = log.maintain_root_retention(SystemTime::now()).unwrap_err();
        let WriterError::RootRetention(error) = error else {
            panic!("missing typed wrapper")
        };
        let result = log.last_root_retention_result().unwrap();
        assert!(Arc::ptr_eq(&error, result.error.as_ref().unwrap()));
        assert!(result.inventory_valid);
        assert_eq!(result.deleted_files, if sync_failure { 2 } else { 1 });
        assert_eq!(
            result.inventory.files.len(),
            if sync_failure { 1 } else { 2 }
        );
        assert_eq!(result.last_successful_at, successful);
        assert_eq!(log.chain.inner.len(), result.inventory.files.len());
        assert!(!log.is_poisoned());
        log.root_faults = RootFaults::default();
        log.maintain_root_retention(SystemTime::now()).unwrap();
        log.close_without_retention().unwrap();
    }
}

#[test]
fn archive_mutation_failure_poison_preserves_files_and_inspection() {
    for explicit_close in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Log::new(dir.path(), config()).unwrap();
        append(&mut log, 1);
        append(&mut log, 2);
        log.set_root_retention_policy(
            RetentionPolicy::default().with_duration_of_journal_files(Duration::from_secs(1)),
        )
        .unwrap();
        log.root_faults.archive_sync = true;
        assert!(
            log.maintain_root_retention(SystemTime::now() + Duration::from_secs(2))
                .is_err()
        );
        assert!(log.is_poisoned());
        let result = log.last_root_retention_result().unwrap();
        assert!(!result.inventory_valid);
        assert!(result.error.is_some());
        assert_eq!(result.deleted_files, 0);
        let inventory = log.inspect_root_retention().unwrap();
        assert_eq!(inventory.files.len(), 2);
        let evidence: Vec<_> = inventory
            .files
            .iter()
            .map(|file| (file.path.clone(), std::fs::read(&file.path).unwrap()))
            .collect();
        assert!(log.sync().is_err());
        assert!(
            log.write_entry_with_timestamps(
                &[b"MESSAGE=blocked"],
                EntryTimestamps::default().with_entry_monotonic_usec(3)
            )
            .is_err()
        );
        if explicit_close {
            assert!(log.close().is_err());
        } else {
            drop(log);
        }
        for (path, bytes) in evidence {
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }
}

#[test]
fn empty_recovered_current_active_is_discarded_on_lazy_startup() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::new(dir.path(), config().with_open_mode(LogOpenMode::Eager)).unwrap();
    let mut active = log.active_file.take().unwrap();
    active.journal_file.sync().unwrap();
    let path = PathBuf::from(active.repository_file.path());
    drop(active);
    drop(log);
    assert!(path.exists());
    let log = Log::new(dir.path(), config()).unwrap();
    assert!(log.active_path().is_none());
    assert!(!path.exists());
    log.close_without_retention().unwrap();
}

#[test]
fn retired_archive_mutation_failure_remains_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::new(dir.path(), config()).unwrap();
    append(&mut log, 1);
    let mut retired_config = config().with_root_retention(false);
    retired_config.origin.machine_id = Some(Uuid::from_bytes([3; 16]));
    let mut retired = Log::new(dir.path(), retired_config).unwrap();
    append(&mut retired, 1);
    let mut retired_active = retired.active_file.take().unwrap();
    retired_active.journal_file.journal_header_mut().state = JournalState::Offline as u8;
    retired_active.journal_file.sync().unwrap();
    let path = PathBuf::from(retired_active.repository_file.path());
    drop(retired_active);
    drop(retired);
    assert_eq!(
        std::fs::read(&path).unwrap()[16],
        JournalState::Offline as u8
    );
    log.root_faults.archive_sync = true;
    assert!(log.maintain_root_retention(SystemTime::now()).is_err());
    assert!(log.is_poisoned());
    assert_eq!(
        std::fs::read(&path).unwrap()[16],
        JournalState::Archived as u8
    );
    assert_eq!(log.inspect_root_retention().unwrap().files.len(), 2);
    let before = std::fs::read(&path).unwrap();
    assert!(log.close().is_err());
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn failed_archive_after_rename_remains_inspectable_and_preserves_evidence() {
    for explicit_close in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Log::new(dir.path(), config()).unwrap();
        append(&mut log, 1);
        let original = log.active_path().unwrap().to_path_buf();
        log.set_root_retention_policy(
            RetentionPolicy::default().with_duration_of_journal_files(Duration::from_secs(1)),
        )
        .unwrap();
        let successful = log.last_root_retention_result().unwrap().last_successful_at;
        log.chain.fail_archive_directory_sync = true;
        assert!(
            log.maintain_root_retention(SystemTime::now() + Duration::from_secs(2))
                .is_err()
        );
        assert!(log.is_poisoned());
        assert!(
            !original.exists(),
            "failure must occur after the actual rename"
        );
        let standalone =
            inspect_root_retention(dir.path(), &Source::Unknown("history".into())).unwrap();
        assert_eq!(standalone.files.len(), 1);
        assert!(!standalone.files[0].active);
        let live = log
            .inspect_root_retention()
            .expect("failed writer remains inspectable");
        assert_eq!(live.files[0].path, standalone.files[0].path);
        let result = log.last_root_retention_result().unwrap();
        assert!(result.error.is_some());
        assert_eq!(result.deleted_files, 0);
        assert_eq!(result.last_successful_at, successful);
        let path = live.files[0].path.clone();
        let bytes = std::fs::read(&path).unwrap();
        assert!(log.sync().is_err());
        if explicit_close {
            assert!(log.close().is_err());
        } else {
            drop(log);
        }
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

struct ForbiddenSizer;
impl LogArtifactSizer for ForbiddenSizer {
    fn journal_artifact_size(&self, _: &Path) -> Result<u64> {
        panic!("unexpected sizer")
    }
}

#[test]
fn invalid_builder_combo_close_and_drop_preserve_active_evidence() {
    for explicit_close in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Log::new(dir.path(), config()).unwrap();
        append(&mut log, 1);
        log.sync().unwrap();
        let path = log.active_path().unwrap().to_path_buf();
        let bytes = std::fs::read(&path).unwrap();
        let mut log = log.with_artifact_sizer(Arc::new(ForbiddenSizer));
        assert!(matches!(log.sync(), Err(WriterError::InvalidConfig(_))));
        assert!(matches!(
            log.set_root_retention_policy(RetentionPolicy::default()),
            Err(WriterError::InvalidConfig(_))
        ));
        if explicit_close {
            assert!(matches!(log.close(), Err(WriterError::InvalidConfig(_))));
        } else {
            drop(log);
        }
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert_eq!(
            inspect_root_retention(dir.path(), &Source::Unknown("history".into()))
                .unwrap()
                .files
                .len(),
            1
        );
    }
}
