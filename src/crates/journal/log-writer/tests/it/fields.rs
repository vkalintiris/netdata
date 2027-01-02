// SPDX-License-Identifier: GPL-3.0-or-later
//! What an entry holds: the fields that a writer takes, refuses, drops and adds.

use crate::support::*;
use journal_core::file::{DEFAULT_COMPRESS_THRESHOLD, MIN_COMPRESS_THRESHOLD};

fn at(realtime: u64, monotonic: u64) -> EntryTimestamps {
    EntryTimestamps::default()
        .with_entry_realtime_usec(realtime)
        .with_entry_monotonic_usec(monotonic)
}

/// The one entry of the one file of a log.
fn only_entry(dir: &TempDir) -> Entry {
    let mut entries = entries(&journal_file_path(dir));
    assert_eq!(entries.len(), 1, "{entries:?}");
    entries.remove(0)
}

#[test]
fn written_entries_land_in_one_file() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    let messages: Vec<String> = (0..10).map(|i| format!("Entry {i}")).collect();
    for message in &messages {
        let field = format!("MESSAGE={message}");
        write_test_entry(&mut log, &[field.as_bytes(), b"PRIORITY=6"]).unwrap();
    }
    log.sync().unwrap();

    let path = journal_file_path(&dir);
    let stored: Vec<_> = entries(&path)
        .iter()
        .map(|entry| entry.field("MESSAGE").unwrap().to_string())
        .collect();
    assert_eq!(stored, messages);
    verify_journalctl_file(&path);
}

#[test]
fn config_uses_systemd_compression_threshold_policy() {
    let config = test_config();
    assert_eq!(config.compression_threshold, DEFAULT_COMPRESS_THRESHOLD);

    let clamped = test_config().with_compression_threshold(1);
    assert_eq!(clamped.compression_threshold, MIN_COMPRESS_THRESHOLD);
}

#[test]
fn test_empty_entry() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();

    let entry: [&[u8]; 0] = [];
    let err = write_test_entry(&mut log, &entry).unwrap_err();
    assert!(
        err.to_string().contains("journal entry has no fields"),
        "unexpected empty entry error: {err}"
    );

    assert_eq!(count_journal_files(&dir), 0);
}

#[test]
fn test_boot_id_injection() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=Test entry", b"PRIORITY=6"]).unwrap();
    log.sync().unwrap();

    let entry = only_entry(&dir);
    assert_eq!(
        entry.field("_BOOT_ID"),
        Some(test_boot_id().as_simple().to_string().as_str())
    );
    assert_eq!(entry.boot_id, test_boot_id());
}

#[test]
fn test_log_journald_policy_preserves_protected_fields() {
    let dir = TempDir::new().unwrap();
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    let realtime = Microseconds::now().get() + 1_000_000;
    let monotonic = journal_common::monotonic_now()
        .expect("read monotonic clock")
        .get()
        + 1_000_000;
    log.write_entry_with_timestamps(
        &[
            b"MESSAGE=journald policy preserves trusted fields",
            b"_HOSTNAME=synthetic-host",
            b"_TRANSPORT=snmptrap",
        ],
        at(realtime, monotonic),
    )
    .unwrap();
    log.sync().unwrap();

    let entry = only_entry(&dir);
    assert_eq!(entry.field("_HOSTNAME"), Some("synthetic-host"));
    assert_eq!(entry.field("_TRANSPORT"), Some("snmptrap"));
    assert_eq!((entry.realtime, entry.monotonic), (realtime, monotonic));
    verify_journalctl_file(&journal_file_path(&dir));
}

#[test]
fn test_log_journal_app_policy_drops_invalid_fields() {
    let dir = TempDir::new().unwrap();
    let config = test_config().with_field_name_policy(FieldNamePolicy::JournalApp);
    let mut log = Log::new(dir.path(), config).unwrap();

    let entry = [
        b"MESSAGE=journal app keeps valid fields" as &[u8],
        b"TEST_ID=journal-app-field-policy",
        b"_HOSTNAME=dropped-host",
        b"foo.bar=dropped-dot",
    ];
    let ts = EntryTimestamps::default()
        .with_entry_realtime_usec(1_700_002_402_000_000)
        .with_entry_monotonic_usec(20);
    log.write_entry_with_timestamps(&entry, ts).unwrap();

    let drop_only = [b"_HOSTNAME=drop-only" as &[u8]];
    let err = log
        .write_entry_with_timestamps(
            &drop_only,
            EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_002_402_000_001)
                .with_entry_monotonic_usec(21),
        )
        .expect_err("drop-only journal-app entry should fail");
    assert!(matches!(err, WriterError::EmptyEntry));

    let malformed = [b"NO_EQUALS" as &[u8]];
    let err = log
        .write_entry_with_timestamps(
            &malformed,
            EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_002_402_000_002)
                .with_entry_monotonic_usec(22),
        )
        .expect_err("malformed journal-app raw payload should fail");
    assert!(matches!(
        err,
        WriterError::Journal(JournalError::InvalidField)
    ));

    let empty_name = [b"=bad" as &[u8]];
    let err = log
        .write_entry_with_timestamps(
            &empty_name,
            EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_002_402_000_003)
                .with_entry_monotonic_usec(23),
        )
        .expect_err("empty journal-app raw field name should fail");
    assert!(matches!(
        err,
        WriterError::Journal(JournalError::InvalidField)
    ));

    log.sync().unwrap();
    drop(log);

    let entry = only_entry(&dir);
    assert_eq!(
        entry.field("MESSAGE"),
        Some("journal app keeps valid fields")
    );
    assert_eq!(entry.field("_HOSTNAME"), None);
    assert_eq!(entry.field("foo.bar"), None);
    verify_journalctl_file(&journal_file_path(&dir));
}

#[test]
fn test_log_raw_policy_allows_structure_only_field_names() {
    let dir = TempDir::new().unwrap();
    let config = test_config().with_field_name_policy(FieldNamePolicy::Raw);
    let mut log = Log::new(dir.path(), config).unwrap();

    let long_payload = format!("{}=long", "a".repeat(1024)).into_bytes();
    let entry = [
        b"lowercase=ok" as &[u8],
        b"foo.bar=dot",
        b"field name=space",
        long_payload.as_slice(),
        b"BINARY=a\0=b",
    ];
    let ts = EntryTimestamps::default()
        .with_entry_realtime_usec(1_700_002_403_000_000)
        .with_entry_monotonic_usec(30);
    log.write_entry_with_timestamps(&entry, ts).unwrap();

    let invalid = [b"=bad" as &[u8]];
    log.write_entry_with_timestamps(
        &invalid,
        EntryTimestamps::default()
            .with_entry_realtime_usec(1_700_002_403_000_001)
            .with_entry_monotonic_usec(31),
    )
    .expect_err("empty raw field name should fail");
    let missing_separator = [b"NO_EQUALS" as &[u8]];
    log.write_entry_with_timestamps(
        &missing_separator,
        EntryTimestamps::default()
            .with_entry_realtime_usec(1_700_002_403_000_002)
            .with_entry_monotonic_usec(32),
    )
    .expect_err("raw payload without '=' should fail");

    log.sync().unwrap();
    drop(log);

    let entry = only_entry(&dir);
    for field in [
        &b"lowercase=ok"[..],
        b"foo.bar=dot",
        b"field name=space",
        &long_payload,
        b"BINARY=a\0=b",
    ] {
        assert!(entry.has(field), "{}", String::from_utf8_lossy(field));
    }
}

#[test]
fn test_log_write_fields_respects_journal_app_and_raw_policies() {
    let app_dir = TempDir::new().unwrap();
    let app_config = test_config().with_field_name_policy(FieldNamePolicy::JournalApp);
    let mut app_log = Log::new(app_dir.path(), app_config).unwrap();
    let app_fields = [
        StructuredField::new(b"MESSAGE", b"structured app valid"),
        StructuredField::new(b"_HOSTNAME", b"drop-host"),
        StructuredField::new(b"foo.bar", b"drop-dot"),
    ];
    app_log
        .write_fields_with_timestamps(
            &app_fields,
            EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_002_404_000_000)
                .with_entry_monotonic_usec(40),
        )
        .unwrap();
    let app_drop_only = [StructuredField::new(b"_HOSTNAME", b"drop-only")];
    let err = app_log
        .write_fields_with_timestamps(
            &app_drop_only,
            EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_002_404_000_001)
                .with_entry_monotonic_usec(41),
        )
        .expect_err("structured journal-app drop-only entry should fail");
    assert!(matches!(err, WriterError::EmptyEntry));
    app_log.sync().unwrap();
    drop(app_log);

    let app = only_entry(&app_dir);
    assert!(app.has(b"MESSAGE=structured app valid"));
    assert_eq!(app.field("_HOSTNAME"), None);
    assert_eq!(app.field("foo.bar"), None);

    let raw_dir = TempDir::new().unwrap();
    let raw_config = test_config().with_field_name_policy(FieldNamePolicy::Raw);
    let mut raw_log = Log::new(raw_dir.path(), raw_config).unwrap();
    let long_name = "a".repeat(1024);
    let long_payload = format!("{}=long", long_name).into_bytes();
    let raw_fields = [
        StructuredField::new(b"lowercase", b"ok"),
        StructuredField::new(b"foo.bar", b"dot"),
        StructuredField::new(b"field name", b"space"),
        StructuredField::new(long_name.as_bytes(), b"long"),
        StructuredField::new(b"BINARY", b"a\0=b"),
    ];
    raw_log
        .write_fields_with_timestamps(
            &raw_fields,
            EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_002_405_000_000)
                .with_entry_monotonic_usec(50),
        )
        .unwrap();
    let invalid_raw = [StructuredField::new(b"BAD=NAME", b"bad")];
    raw_log
        .write_fields_with_timestamps(
            &invalid_raw,
            EntryTimestamps::default()
                .with_entry_realtime_usec(1_700_002_405_000_001)
                .with_entry_monotonic_usec(51),
        )
        .expect_err("structured raw field name containing '=' should fail");
    raw_log.sync().unwrap();
    drop(raw_log);

    let raw = only_entry(&raw_dir);
    for field in [
        &b"lowercase=ok"[..],
        b"foo.bar=dot",
        b"field name=space",
        &long_payload,
        b"BINARY=a\0=b",
    ] {
        assert!(raw.has(field), "{}", String::from_utf8_lossy(field));
    }
}
