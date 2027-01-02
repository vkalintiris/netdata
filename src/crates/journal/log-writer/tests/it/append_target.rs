// SPDX-License-Identifier: GPL-3.0-or-later
//! Which active file a writer goes on to write, and what becomes of one that it cannot extend.

use crate::support::*;

fn patch(path: &Path, offset: u64, value: &[u8]) {
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(value).unwrap();
}

fn read<const N: usize>(path: &Path, offset: u64) -> [u8; N] {
    let mut file = fs::File::open(path).unwrap();
    file.seek(SeekFrom::Start(offset)).unwrap();
    let mut bytes = [0; N];
    file.read_exact(&mut bytes).unwrap();
    bytes
}

fn read_u32(path: &Path, offset: u64) -> u32 {
    u32::from_le_bytes(read(path, offset))
}

fn read_u64(path: &Path, offset: u64) -> u64 {
    u64::from_le_bytes(read(path, offset))
}

const LIMIT: u64 = 1 << 55;

/// A named patch that makes a valid file one the writer must not extend.
type AppendTargetCase = (&'static str, fn(&Path));

/// Files systemd's writer refuses to extend and that earlier releases
/// could leave behind.
fn append_target_cases() -> Vec<AppendTargetCase> {
    vec![
        ("header-size-280", |path| {
            let arena = read_u64(path, 96);
            patch(path, 88, &280u64.to_le_bytes());
            patch(path, 96, &(arena - 8).to_le_bytes());
        }),
        ("unknown-compatible-flag", |path| {
            patch(path, 8, &(read_u32(path, 8) | 1 << 3).to_le_bytes())
        }),
        ("no-tail-entry-boot-id-flag", |path| {
            patch(path, 8, &(read_u32(path, 8) & !2).to_le_bytes())
        }),
        ("archived", |path| {
            patch(path, 16, &[JournalState::Archived as u8])
        }),
        ("zero-head-realtime", |path| {
            patch(path, 184, &0u64.to_le_bytes())
        }),
        ("head-realtime-limit", |path| {
            patch(path, 184, &LIMIT.to_le_bytes())
        }),
        ("tail-realtime-limit", |path| {
            patch(path, 192, &LIMIT.to_le_bytes())
        }),
        ("tail-monotonic-limit", |path| {
            patch(path, 200, &LIMIT.to_le_bytes())
        }),
        ("null-tail-boot-id", |path| patch(path, 56, &[0; 16])),
        // This writer cannot restore sealing state, so it does not continue
        // sealed files.
        ("sealed", |path| {
            patch(path, 8, &(read_u32(path, 8) | 1).to_le_bytes())
        }),
    ]
}

#[test]
fn log_sets_aside_active_file_it_cannot_extend() {
    for strict in [false, true] {
        for (name, mutate) in append_target_cases() {
            // Default chain naming already treats an archived file as history.
            if !strict && name == "archived" {
                continue;
            }
            let dir = TempDir::new().unwrap();
            let machine_id = test_machine_id();
            let journal_dir = dir.path().join(machine_id.as_simple().to_string());
            fs::create_dir_all(&journal_dir).unwrap();
            let boot_id = test_boot_id();
            let seqnum_id = uuid::Uuid::from_u128(0x606162636465666768696a6b6c6d6e6f);
            let head_realtime = 1_700_020_300_000_000_u64;
            let path = if strict {
                journal_dir.join("system.journal")
            } else {
                journal_dir.join(format!(
                    "system@{}-{:016x}-{:016x}.journal",
                    seqnum_id.simple(),
                    1,
                    head_realtime
                ))
            };
            write_online_test_journal(&path, machine_id, boot_id, seqnum_id, head_realtime);
            if strict {
                // Closed, so only the damage can make the writer refuse it.
                patch(&path, 16, &[JournalState::Offline as u8]);
            }
            mutate(&path);

            let mut log =
                Log::new(dir.path(), test_config().with_strict_systemd_naming(strict)).unwrap();
            // With an archive name, a file that readers can open stays where it is.
            let kept = !strict && name != "header-size-280";
            assert_eq!(path.exists(), kept, "{name}, strict={strict}");
            assert_eq!(
                disposed_journal_paths(&journal_dir).len(),
                usize::from(!kept),
                "{name}, strict={strict}"
            );
            if kept {
                assert_eq!(read::<1>(&path, 16)[0], JournalState::Archived as u8);
            }
            // An out-of-range tail is not a clock floor for the new file. A fresh
            // Rust chain floors realtime at the current time.
            let realtime = Microseconds::now().get() + 10_000_000;
            log.write_entry_with_timestamps(
                &[b"MESSAGE=set aside"],
                EntryTimestamps::default()
                    .with_entry_realtime_usec(realtime)
                    .with_entry_monotonic_usec(3),
            )
            .unwrap_or_else(|err| panic!("{name}, strict={strict}: {err:?}"));
            let active = log.active_file().expect("replacement active file");
            let file = File::from_path(Path::new(active.path())).expect("replacement path");
            let journal = JournalFile::<Mmap>::open(&file, 4096).expect("open replacement");
            let header = journal.journal_header_ref();
            assert_eq!(
                (header.head_entry_seqnum, header.tail_entry_seqnum),
                (3, 3),
                "{name}, strict={strict}"
            );
            assert_eq!(
                header.tail_entry_realtime, realtime,
                "{name}, strict={strict}"
            );
        }
    }
}

/// Headers every open refuses; patched into a valid online file.
fn every_open_refusal_cases() -> Vec<AppendTargetCase> {
    vec![
        ("state-3", |path| patch(path, 16, &[3])),
        ("sealed-header-232", |path| {
            let arena = read_u64(path, 96);
            patch(path, 8, &(read_u32(path, 8) | 1).to_le_bytes());
            patch(path, 88, &232u64.to_le_bytes());
            patch(path, 96, &(arena + 40).to_le_bytes());
        }),
    ]
}

fn write_refused_active(journal_dir: &Path, strict: bool, mutate: fn(&Path)) -> std::path::PathBuf {
    fs::create_dir_all(journal_dir).unwrap();
    let seqnum_id = uuid::Uuid::from_u128(0x707172737475767778797a7b7c7d7e7f);
    let head_realtime = 1_700_020_400_000_000_u64;
    let path = if strict {
        journal_dir.join("system.journal")
    } else {
        journal_dir.join(format!(
            "system@{}-{:016x}-{:016x}.journal",
            seqnum_id.simple(),
            1,
            head_realtime
        ))
    };
    write_online_test_journal(
        &path,
        test_machine_id(),
        test_boot_id(),
        seqnum_id,
        head_realtime,
    );
    mutate(&path);
    path
}

// journald sets these aside through -EBADMSG and continues the sequence.
#[test]
fn log_sets_aside_active_file_with_refused_header() {
    for strict in [false, true] {
        for (name, mutate) in every_open_refusal_cases() {
            let dir = TempDir::new().unwrap();
            let journal_dir = dir.path().join(test_machine_id().as_simple().to_string());
            let path = write_refused_active(&journal_dir, strict, mutate);

            let mut log =
                Log::new(dir.path(), test_config().with_strict_systemd_naming(strict)).unwrap();
            // Default chain naming only treats online files as active, so
            // state 3 stays behind as history.
            let expected = usize::from(strict || name != "state-3");
            assert_eq!(
                disposed_journal_paths(&journal_dir).len(),
                expected,
                "{name}, strict={strict}"
            );
            let realtime = Microseconds::now().get() + 10_000_000;
            log.write_entry_with_timestamps(
                &[b"MESSAGE=set aside"],
                EntryTimestamps::default()
                    .with_entry_realtime_usec(realtime)
                    .with_entry_monotonic_usec(3),
            )
            .unwrap_or_else(|err| panic!("{name}, strict={strict}: {err:?}"));
            let active = log.active_file().expect("replacement active file");
            if !strict {
                assert_ne!(active.path(), path.to_str().unwrap(), "{name}");
            }
            let file = File::from_path(Path::new(active.path())).expect("replacement path");
            let journal = JournalFile::<Mmap>::open(&file, 4096).expect("open replacement");
            let header = journal.journal_header_ref();
            assert_eq!(
                (header.head_entry_seqnum, header.tail_entry_seqnum),
                (3, 3),
                "{name}, strict={strict}"
            );
        }
    }
}

// A root Log can neither keep a disposed file nor archive a header every open
// refuses, so it reports the error and leaves the file alone.
#[test]
fn root_log_refuses_active_file_with_refused_header() {
    for (name, mutate) in every_open_refusal_cases() {
        let dir = TempDir::new().unwrap();
        let journal_dir = dir.path().join(test_machine_id().as_simple().to_string());
        let path = write_refused_active(&journal_dir, true, mutate);
        let before = fs::read(&path).unwrap();

        let config = test_config()
            .with_strict_systemd_naming(true)
            .with_root_retention(true);
        assert!(Log::new(dir.path(), config).is_err(), "{name}");
        assert_eq!(fs::read(&path).unwrap(), before, "{name}");
        assert!(disposed_journal_paths(&journal_dir).is_empty(), "{name}");
    }
}

// Root inventory
// refuses disposed files, so a root Log archives the file instead.
#[test]
fn root_log_archives_active_file_it_cannot_extend() {
    let mut cases: Vec<AppendTargetCase> = vec![("beyond-4gib", |path| {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_len((1 << 32) + 4096).unwrap();
    })];
    cases.extend(append_target_cases().into_iter().filter(|(name, _)| {
        // Root inventory already refused head realtime above tail realtime.
        matches!(
            *name,
            "archived"
                | "zero-head-realtime"
                | "tail-realtime-limit"
                | "tail-monotonic-limit"
                | "null-tail-boot-id"
                | "sealed"
        )
    }));
    for (name, mutate) in cases {
        let dir = TempDir::new().unwrap();
        let machine_id = test_machine_id();
        let journal_dir = dir.path().join(machine_id.as_simple().to_string());
        fs::create_dir_all(&journal_dir).unwrap();
        let seqnum_id = uuid::Uuid::from_u128(0x606162636465666768696a6b6c6d6e6f);
        let path = journal_dir.join("system.journal");
        write_online_test_journal(
            &path,
            machine_id,
            test_boot_id(),
            seqnum_id,
            1_700_020_300_000_000,
        );
        mutate(&path);
        let archive = journal_dir.join(format!(
            "system@{}-{:016x}-{:016x}.journal",
            seqnum_id.simple(),
            1,
            read_u64(&path, 184)
        ));

        let config = test_config()
            .with_strict_systemd_naming(true)
            .with_root_retention(true);
        let mut log = Log::new(dir.path(), config).unwrap_or_else(|err| panic!("{name}: {err:?}"));
        assert!(disposed_journal_paths(&journal_dir).is_empty(), "{name}");
        assert!(!path.exists(), "{name}: active path still exists");
        let file = File::from_path(&archive).expect("archive path");
        let journal = JournalFile::<Mmap>::open(&file, 4096)
            .unwrap_or_else(|err| panic!("{name}: open archive {err:?}"));
        let header = journal.journal_header_ref();
        assert_eq!(
            (header.state, header.n_entries),
            (JournalState::Archived as u8, 2),
            "{name}"
        );
        drop(journal);

        let realtime = Microseconds::now().get() + 10_000_000;
        log.write_entry_with_timestamps(
            &[b"MESSAGE=root set aside"],
            EntryTimestamps::default()
                .with_entry_realtime_usec(realtime)
                .with_entry_monotonic_usec(3),
        )
        .unwrap_or_else(|err| panic!("{name}: {err:?}"));
        let journal = JournalFile::<Mmap>::open(&File::from_path(&path).unwrap(), 4096).unwrap();
        let header = journal.journal_header_ref();
        assert_eq!(
            (header.head_entry_seqnum, header.tail_entry_seqnum),
            (3, 3),
            "{name}"
        );
    }
}

#[test]
fn log_refuses_out_of_range_timestamps_without_moving_its_clocks() {
    // A zero realtime cannot reach the writer: Log raises it to its clock floor.
    for (name, realtime, monotonic) in [
        ("realtime-limit", Some(LIMIT), 10),
        ("monotonic-limit", None, LIMIT),
    ] {
        let dir = TempDir::new().unwrap();
        let mut log = Log::new(dir.path(), test_config()).unwrap();
        let mut timestamps = EntryTimestamps::default().with_entry_monotonic_usec(monotonic);
        if let Some(realtime) = realtime {
            timestamps = timestamps.with_entry_realtime_usec(realtime);
        }
        let err = log
            .write_entry_with_timestamps(&[b"MESSAGE=out of range"], timestamps)
            .expect_err(name);
        assert!(
            matches!(err, WriterError::Journal(JournalError::TimestampOutOfRange)),
            "{name}: {err:?}"
        );
        assert_eq!(
            count_journal_files(&dir),
            0,
            "{name}: refused before rotation"
        );
        let valid = Microseconds::now().get() + 10_000_000;
        log.write_entry_with_timestamps(
            &[b"MESSAGE=valid"],
            EntryTimestamps::default()
                .with_entry_realtime_usec(valid)
                .with_entry_monotonic_usec(5),
        )
        .unwrap_or_else(|err| panic!("{name}: {err:?}"));
        let path = journal_file_path(&dir);
        let file = File::from_path(&path).unwrap();
        let journal = JournalFile::<Mmap>::open(&file, 4096).unwrap();
        let header = journal.journal_header_ref();
        assert_eq!(header.tail_entry_realtime, valid, "{name}");
        assert_eq!(header.tail_entry_monotonic, 5, "{name}");
    }
}

fn write_online_test_journal(
    path: &Path,
    machine_id: uuid::Uuid,
    boot_id: uuid::Uuid,
    seqnum_id: uuid::Uuid,
    head_realtime: u64,
) {
    let file = File::from_path(path).expect("journal path should parse");
    let options = JournalFileOptions::new(machine_id, boot_id, seqnum_id).with_keyed_hash(true);
    let mut journal = JournalFile::<MmapMut>::create(&file, options).unwrap();
    let mut writer = JournalWriter::new(&mut journal, 1, boot_id).unwrap();
    writer
        .add_entry(
            &mut journal,
            &[b"MESSAGE=replaceable active 0"],
            head_realtime,
            1,
        )
        .unwrap();
    writer
        .add_entry(
            &mut journal,
            &[b"MESSAGE=replaceable active 1"],
            head_realtime + 1,
            2,
        )
        .unwrap();
    journal.sync().unwrap();
}

fn clear_keyed_hash_flag(path: &Path) {
    const INCOMPATIBLE_FLAGS_OFFSET: u64 = 12;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let mut buf = [0u8; 4];
    file.seek(SeekFrom::Start(INCOMPATIBLE_FLAGS_OFFSET))
        .unwrap();
    file.read_exact(&mut buf).unwrap();
    let mut flags = u32::from_le_bytes(buf);
    flags &= !(HeaderIncompatibleFlags::KeyedHash as u32);
    file.seek(SeekFrom::Start(INCOMPATIBLE_FLAGS_OFFSET))
        .unwrap();
    file.write_all(&flags.to_le_bytes()).unwrap();
}

fn write_header_size(path: &Path, header_size: u64) {
    const HEADER_SIZE_OFFSET: u64 = 88;
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(HEADER_SIZE_OFFSET)).unwrap();
    file.write_all(&header_size.to_le_bytes()).unwrap();
}

fn write_data_hash_table_offset(path: &Path, offset: u64) {
    const DATA_HASH_TABLE_OFFSET: u64 = 104;
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(DATA_HASH_TABLE_OFFSET)).unwrap();
    file.write_all(&offset.to_le_bytes()).unwrap();
}

#[test]
fn test_default_chain_replaces_unsupported_online_active_file() {
    let dir = TempDir::new().unwrap();
    let machine_id = test_machine_id();
    let journal_dir = dir.path().join(machine_id.as_simple().to_string());
    fs::create_dir_all(&journal_dir).unwrap();

    let boot_id = test_boot_id();
    let seqnum_id = uuid::Uuid::from_u128(0x404142434445464748494a4b4c4d4e4f);
    let head_realtime = 1_700_020_100_000_000_u64;
    let path = journal_dir.join(format!(
        "system@{}-{:016x}-{:016x}.journal",
        seqnum_id.simple(),
        1,
        head_realtime
    ));
    write_online_test_journal(&path, machine_id, boot_id, seqnum_id, head_realtime);
    clear_keyed_hash_flag(&path);
    write_data_hash_table_offset(&path, fs::metadata(&path).unwrap().len() + 4096);

    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64;
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_micros() as u64;
    assert!(
        !path.exists(),
        "unsupported online active file should be moved out of the way"
    );
    let disposed = disposed_journal_paths(&journal_dir);
    assert_eq!(
        disposed.len(),
        1,
        "unsupported active file should be retained as .journal~"
    );
    // systemd names disposed files with CLOCK_REALTIME microseconds.
    let name = disposed[0].file_name().unwrap().to_str().unwrap();
    let stamp = name
        .rsplit_once('@')
        .and_then(|(_, rest)| rest.split_once('-'))
        .map(|(stamp, _)| u64::from_str_radix(stamp, 16).unwrap())
        .expect("disposed name timestamp");
    assert!(
        (before..=after).contains(&stamp),
        "disposed timestamp {stamp} outside [{before}, {after}] microseconds"
    );
    log.write_entry_with_timestamps(
        &[b"MESSAGE=replaced default active"],
        EntryTimestamps::default()
            .with_entry_realtime_usec(head_realtime + 2)
            .with_entry_monotonic_usec(3),
    )
    .unwrap();
    let active = log.active_file().expect("replacement active file");
    assert_ne!(active.path(), path.to_str().unwrap());

    let file = File::from_path(Path::new(active.path())).expect("replacement journal path");
    let journal = JournalFile::<Mmap>::open(&file, 4096).expect("open replacement journal");
    let header = journal.journal_header_ref();
    assert_eq!(header.head_entry_seqnum, 3);
    assert_eq!(header.tail_entry_seqnum, 3);
}

#[test]
fn test_strict_systemd_replaces_outdated_active_file() {
    let dir = TempDir::new().unwrap();
    let machine_id = test_machine_id();
    let journal_dir = dir.path().join(machine_id.as_simple().to_string());
    fs::create_dir_all(&journal_dir).unwrap();

    let boot_id = test_boot_id();
    let seqnum_id = uuid::Uuid::from_u128(0x505152535455565758595a5b5c5d5e5f);
    let head_realtime = 1_700_020_200_000_000_u64;
    let path = journal_dir.join("system.journal");
    write_online_test_journal(&path, machine_id, boot_id, seqnum_id, head_realtime);
    write_header_size(&path, 264);

    let mut log = Log::new(dir.path(), test_config().with_strict_systemd_naming(true)).unwrap();
    assert!(
        !path.exists(),
        "outdated strict active file should be moved out of the way before append"
    );
    assert_eq!(
        disposed_journal_paths(&journal_dir).len(),
        1,
        "outdated active file should be retained as .journal~"
    );
    log.write_entry_with_timestamps(
        &[b"MESSAGE=replaced strict active"],
        EntryTimestamps::default()
            .with_entry_realtime_usec(head_realtime + 2)
            .with_entry_monotonic_usec(3),
    )
    .unwrap();
    let active = log.active_file().expect("replacement active file");
    assert_eq!(
        Path::new(active.path()).file_name().unwrap(),
        "system.journal"
    );

    let file = File::from_path(Path::new(active.path())).expect("replacement journal path");
    let journal = JournalFile::<Mmap>::open(&file, 4096).expect("open replacement journal");
    let header = journal.journal_header_ref();
    assert_eq!(header.head_entry_seqnum, 3);
    assert_eq!(header.tail_entry_seqnum, 3);
}
