// SPDX-License-Identifier: GPL-3.0-or-later
//! After a write that failed half way, nothing touches the files any more.

use super::*;

#[test]
fn poisoned_first_append_close_and_drop_preserve_active_file() {
    for compact in [false, true] {
        for explicit_close in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let config = unrotated_config()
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
    let dir = tempfile::tempdir().unwrap();
    let config = unrotated_config();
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
