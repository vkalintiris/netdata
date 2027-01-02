// SPDX-License-Identifier: GPL-3.0-or-later
//! An active file that cannot take one more entry.
// The core refusal itself is covered by journal-core append_refuses_entry_that_could_reach_four_gib.

use super::*;

#[test]
fn log_continues_in_new_file_when_active_file_is_full() {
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
