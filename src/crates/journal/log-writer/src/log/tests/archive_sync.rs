// SPDX-License-Identifier: GPL-3.0-or-later
//! Which archived files are synced, and who asks for none of it.

use super::*;

fn create_online_chain_active(dir: &TempDir) -> PathBuf {
    let mut log = Log::new(
        dir.path(),
        test_config().with_rotation_policy(RotationPolicy::default().with_number_of_entries(10)),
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
    ARCHIVE_SYNC_CALLS.set(0);
    let dir = tempfile::tempdir().expect("create temp dir");
    let mut log = Log::new(dir.path(), test_config()).expect("create log");

    write_test_entry(&mut log, b"MESSAGE=first", 1);
    write_test_entry(&mut log, b"MESSAGE=second", 2);

    assert_eq!(
        ARCHIVE_SYNC_CALLS.get(),
        1,
        "default rotation should sync the outgoing archived file"
    );
}

#[test]
fn sync_on_archive_false_skips_archive_sync_and_keeps_files_readable() {
    ARCHIVE_SYNC_CALLS.set(0);
    let dir = tempfile::tempdir().expect("create temp dir");
    let mut log =
        Log::new(dir.path(), test_config().with_sync_on_archive(false)).expect("create log");

    write_test_entry(&mut log, b"MESSAGE=first", 1);
    write_test_entry(&mut log, b"MESSAGE=second", 2);
    log.close().expect("close log");

    assert_eq!(
        ARCHIVE_SYNC_CALLS.get(),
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
    ARCHIVE_SYNC_CALLS.set(0);
    let dir = tempfile::tempdir().expect("create temp dir");

    {
        let mut log =
            Log::new(dir.path(), test_config().with_sync_on_archive(false)).expect("create log");
        write_test_entry(&mut log, b"MESSAGE=drop-opt-out", 1);
    }

    assert_eq!(
        ARCHIVE_SYNC_CALLS.get(),
        0,
        "opt-out must skip best-effort Drop archive sync"
    );
}

#[test]
fn close_without_retention_preserves_archive_sync_policy() {
    for strict in [false, true] {
        for sync in [false, true] {
            ARCHIVE_SYNC_CALLS.set(0);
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
            assert_eq!(ARCHIVE_SYNC_CALLS.get(), usize::from(sync));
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
    let default_dir = tempfile::tempdir().expect("create default temp dir");
    let default_active = create_online_chain_active(&default_dir);
    ARCHIVE_SYNC_CALLS.set(0);
    let _default_log = Log::new(
        default_dir.path(),
        test_config()
            .with_rotation_policy(RotationPolicy::default().with_number_of_entries(10))
            .with_strict_systemd_naming(true),
    )
    .expect("open strict log");
    assert_eq!(
        ARCHIVE_SYNC_CALLS.get(),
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
    ARCHIVE_SYNC_CALLS.set(0);
    let _opt_out_log = Log::new(
        opt_out_dir.path(),
        test_config()
            .with_rotation_policy(RotationPolicy::default().with_number_of_entries(10))
            .with_strict_systemd_naming(true)
            .with_sync_on_archive(false),
    )
    .expect("open strict opt-out log");
    assert_eq!(
        ARCHIVE_SYNC_CALLS.get(),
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
