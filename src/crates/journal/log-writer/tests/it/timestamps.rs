// SPDX-License-Identifier: GPL-3.0-or-later
//! The clocks of the entries: given, missing, out of order, after a restart and after a reboot.

use crate::support::*;
use journal_core::file::{Direction, EntryWriteOptions};

fn at(realtime: u64, monotonic: u64) -> EntryTimestamps {
    EntryTimestamps::default()
        .with_entry_realtime_usec(realtime)
        .with_entry_monotonic_usec(monotonic)
}

#[test]
#[allow(deprecated)]
fn test_write_entry_requires_explicit_monotonic_timestamp() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();

    let entry = [b"MESSAGE=missing monotonic" as &[u8]];
    let err = log.write_entry(&entry, None).unwrap_err();
    assert!(
        err.to_string()
            .contains("entry monotonic timestamp is required"),
        "unexpected missing monotonic error: {err}"
    );
    assert_eq!(count_journal_files(&dir), 0);
}

#[test]
fn test_entry_realtime_override_is_clamped_monotonic() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=first"]).unwrap();
    let ts = next_test_timestamps().with_entry_realtime_usec(0);
    log.write_entry_with_timestamps(&[b"MESSAGE=second"], ts)
        .unwrap();
    log.sync().unwrap();

    let path = journal_file_path(&dir);
    verify_journalctl_file(&path);
    let [first, second] = &entries(&path)[..] else {
        panic!("two entries")
    };
    assert_eq!(second.realtime, first.realtime + 1);
}

#[test]
fn test_entry_monotonic_override_is_clamped_monotonic() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=first"]).unwrap();
    let ts = EntryTimestamps::default().with_entry_monotonic_usec(0);
    log.write_entry_with_timestamps(&[b"MESSAGE=second"], ts)
        .unwrap();
    log.sync().unwrap();

    let path = journal_file_path(&dir);
    verify_journalctl_file(&path);
    let [first, second] = &entries(&path)[..] else {
        panic!("two entries")
    };
    assert_eq!(second.monotonic, first.monotonic + 1);
}

#[test]
fn test_source_timestamp_is_preserved_with_entry_override() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    let ts = next_test_timestamps()
        .with_entry_realtime_usec(1)
        .with_source_realtime_usec(123_456);
    log.write_entry_with_timestamps(&[b"MESSAGE=source-ts"], ts)
        .unwrap();
    log.sync().unwrap();

    let entry = &entries(&journal_file_path(&dir))[0];
    assert_eq!(entry.field("_SOURCE_REALTIME_TIMESTAMP"), Some("123456"));
}

#[test]
fn test_monotonic_override_remains_strict_after_restart() {
    let dir = TempDir::new().unwrap();
    // The second entry has the same monotonic time as the first, which is on disk by then.
    for realtime in [1_000_000, 1] {
        let mut log = Log::new(dir.path(), test_config()).unwrap();
        log.write_entry_with_timestamps(&[b"MESSAGE=restart"], at(realtime, 1_000_000))
            .unwrap();
        log.sync().unwrap();
    }

    for path in journal_file_paths(&dir) {
        verify_journalctl_file(&path);
    }
    let mut monotonic: Vec<_> = all_entries(&dir).iter().map(|e| e.monotonic).collect();
    monotonic.sort_unstable();
    assert_eq!(monotonic.len(), 2);
    assert!(monotonic[1] > monotonic[0], "{monotonic:?}");
}

#[test]
fn test_different_boot_does_not_seed_monotonic_clamp_from_previous_tail() {
    let dir = TempDir::new().unwrap();
    let boots = [Uuid::from_bytes([0xaa; 16]), Uuid::from_bytes([0xbb; 16])];
    for (boot, realtime, monotonic) in [
        (boots[0], 1_700_003_100_000_000, 100),
        (boots[1], 1_700_003_100_000_001, 1),
    ] {
        let config = test_config()
            .with_identity_mode(LogIdentityMode::Strict)
            .with_boot_id(boot);
        let mut log = Log::new(dir.path(), config).unwrap();
        log.write_entry_with_timestamps(&[b"MESSAGE=cross boot"], at(realtime, monotonic))
            .unwrap();
        log.sync().unwrap();
    }

    for path in journal_file_paths(&dir) {
        verify_journalctl_file(&path);
    }
    let stored: Vec<_> = all_entries(&dir)
        .iter()
        .map(|e| (e.monotonic, e.boot_id))
        .collect();
    assert_eq!(stored, [(100, boots[0]), (1, boots[1])]);
}

#[test]
fn log_preserves_monotonic_floor_for_interleaved_boots() {
    let boot_a = uuid::Uuid::from_bytes([0xa; 16]);
    let boot_b = uuid::Uuid::from_bytes([0xb; 16]);
    for (max_entries, reopen, missing_tail_boot) in [
        (None, false, false),
        (Some(1), false, false),
        (Some(1), true, false),
        (Some(1), true, true),
    ] {
        let dir = TempDir::new().unwrap();
        let mut config = test_config()
            .with_boot_id(boot_a)
            .with_strict_systemd_naming(true)
            .with_root_retention(true);
        if let Some(max_entries) = max_entries {
            config = config.with_rotation_policy(
                RotationPolicy::default().with_number_of_entries(max_entries),
            );
        }
        let mut log = Log::new(dir.path(), config.clone()).unwrap();
        append_boot(&mut log, Some(boot_a), 100, 1);
        append_boot(&mut log, Some(boot_b), 1, 2);
        let mut modified_archive = None;
        if reopen {
            log.close().unwrap();
            if missing_tail_boot {
                let path = journal_file_paths(&dir).pop().unwrap();
                clear_tail_boot_id(&path);
                modified_archive = Some(path);
            }
            log = Log::new(dir.path(), config).unwrap();
        }
        append_boot(&mut log, None, 20, 3);
        log.close().unwrap();

        let boot_payload = format!("_BOOT_ID={}", boot_a.simple());
        let mut found = false;
        for path in journal_file_paths(&dir) {
            if modified_archive.as_ref() != Some(&path) {
                verify_journalctl_file(&path);
            }
            let file = JournalFile::<Mmap>::open(&File::from_path(&path).unwrap(), 4096).unwrap();
            let bytes = boot_payload.as_bytes();
            let Some(data) = file.find_data_offset(file.hash(bytes), bytes).unwrap() else {
                continue;
            };
            let entry = file
                .data_object_directed_partition_point(
                    data,
                    |offset| Ok(file.entry_ref(offset)?.header.monotonic < 101),
                    Direction::Forward,
                )
                .unwrap();
            if let Some(offset) = entry {
                let header = file.entry_ref(offset).unwrap().header;
                assert_eq!(
                    (header.seqnum, header.monotonic, header.boot_id),
                    (3, 101, *boot_a.as_bytes()),
                );
                found = true;
            }
        }
        assert!(
            found,
            "boot A seek after interleaving, limit={max_entries:?}, reopen={reopen}, missing_tail_boot={missing_tail_boot}"
        );
    }
}

fn clear_tail_boot_id(path: &Path) {
    const TAIL_BOOT_ID_OFFSET: u64 = 56;
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(TAIL_BOOT_ID_OFFSET)).unwrap();
    file.write_all(uuid::Uuid::nil().as_bytes()).unwrap();
}

fn append_boot(log: &mut Log, boot: Option<uuid::Uuid>, monotonic: u64, sequence: u64) {
    let fields = [StructuredField::new(b"MESSAGE", b"boot ordering")];
    let timestamps = EntryTimestamps::default()
        .with_entry_realtime_usec(1_700_003_100_000_000 + sequence)
        .with_entry_monotonic_usec(monotonic);
    let options = EntryWriteOptions {
        boot_id: boot,
        ..EntryWriteOptions::default()
    };
    log.write_fields_with_options(&fields, timestamps, options)
        .unwrap();
}
