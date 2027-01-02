// SPDX-License-Identifier: GPL-3.0-or-later
//! What a writer makes of the files of one that was killed, or that still runs.

use crate::support::*;
use journal_core::file::EntryWriteOptions;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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

        let observer = Arc::new(Events::default());
        let mut log =
            Log::new_with_lifecycle_observer(dir.path(), test_config(), observer.clone()).unwrap();
        let events = observer.take();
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
    // root writes whatever the permissions say
    let refused = fs::OpenOptions::new().write(true).open(&crashed).is_err();
    if !nd_test::has("a user whom file permissions hold back", refused) {
        return;
    }
    let mut log = Log::new(dir.path(), test_config()).unwrap();
    write_test_entry(&mut log, &[b"MESSAGE=after"]).unwrap();
    assert_ne!(log.active_path().unwrap(), crashed);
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

/// An open file does not prove that its writer is gone: two processes can overlap at a restart.
#[test]
fn a_new_writer_does_not_destroy_entries_that_another_one_writes() {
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
        let written = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    write_test_entry(&mut first, &[b"MESSAGE=first"]).unwrap();
                    written.fetch_add(1, Ordering::Relaxed);
                }
            });
            let more = |than: usize| {
                nd_test::wait_until("entries of the first writer", || {
                    written.load(Ordering::Relaxed) > than
                })
            };
            more(0);
            let second = Log::new(dir.path(), test_config());
            more(written.load(Ordering::Relaxed) + 1);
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
/// A kill can stop the writer between any two writes to the file. The numbers in the header then
const RECOVERY_OLD_MONOTONIC: u64 = 86_400_000_000;

const RECOVERY_REALTIME: u64 = 1_700_003_100_000_000;

fn recovery_config(boot: uuid::Uuid, owner: bool) -> Config {
    test_config()
        .with_boot_id(boot)
        .with_root_retention(owner)
        .with_strict_systemd_naming(owner)
        .with_rotation_policy(RotationPolicy::default().with_number_of_entries(3))
}

fn recovery_timestamps(realtime: u64, monotonic: u64) -> EntryTimestamps {
    EntryTimestamps::default()
        .with_entry_realtime_usec(realtime)
        .with_entry_monotonic_usec(monotonic)
}

/// Leaves one durable, still-online active file, as a writer crash does.
fn seed_recovered_active(dir: &Path, boot: uuid::Uuid, owner: bool) -> [u8; 16] {
    let mut log = Log::new(dir, recovery_config(boot, owner)).unwrap();
    log.write_entry_with_timestamps(
        &[b"MESSAGE=old boot"],
        recovery_timestamps(RECOVERY_REALTIME, RECOVERY_OLD_MONOTONIC),
    )
    .unwrap();
    log.sync().unwrap();
    // Skipping Drop keeps the file online without archiving it.
    std::mem::forget(log);

    let machine_dir = dir.join(test_machine_id().as_simple().to_string());
    let seed = journals_in(&machine_dir);
    assert_eq!(seed.len(), 1);
    let seed_file = JournalFile::<Mmap>::open(&File::from_path(&seed[0]).unwrap(), 4096).unwrap();
    seed_file.journal_header_ref().seqnum_id
}

fn append_recovery_entries(dir: &Path, boot_a: uuid::Uuid, boot_b: uuid::Uuid, owner: bool) {
    let mut log = Log::new(dir, recovery_config(boot_b, owner)).unwrap();
    assert_eq!(log.boot_id(), boot_b, "owner={owner}");
    let fields = [StructuredField::new(b"MESSAGE", b"new write")];
    log.write_fields_with_options(
        &fields,
        recovery_timestamps(RECOVERY_REALTIME + 1, 42),
        EntryWriteOptions::default().boot_id(boot_a),
    )
    .unwrap();
    log.write_entry_with_timestamps(
        &[b"MESSAGE=new boot"],
        recovery_timestamps(RECOVERY_REALTIME + 2, 42),
    )
    .unwrap();
    log.write_fields_with_options(
        &fields,
        recovery_timestamps(RECOVERY_REALTIME + 3, 42),
        EntryWriteOptions::default().boot_id(boot_b),
    )
    .unwrap();
    log.write_entry_with_timestamps(
        &[b"MESSAGE=same boot"],
        recovery_timestamps(RECOVERY_REALTIME + 4, 0),
    )
    .unwrap();
    log.close().unwrap();
    let mut restarted = Log::new(dir, recovery_config(boot_b, owner)).unwrap();
    restarted
        .write_entry_with_timestamps(
            &[b"MESSAGE=same boot restart"],
            recovery_timestamps(RECOVERY_REALTIME + 5, 0),
        )
        .unwrap();
    restarted.close().unwrap();
}

/// (seqnum, boot ID, monotonic) of every entry. The `_BOOT_ID` field of each one names the
/// boot in its header.
fn collect_recovery_rows(machine_dir: &Path, seqnum_id: [u8; 16]) -> Vec<(u64, Uuid, u64)> {
    let mut rows = Vec::new();
    let files = journals_in(machine_dir);
    assert_eq!(files.len(), 4);
    for path in files {
        verify_journalctl_file(&path);
        let file = JournalFile::<Mmap>::open(&File::from_path(&path).unwrap(), 4096).unwrap();
        assert_eq!(file.journal_header_ref().seqnum_id, seqnum_id);
        for entry in entries(&path) {
            let boot = entry.boot_id.as_simple().to_string();
            assert_eq!(entry.field("_BOOT_ID"), Some(boot.as_str()));
            rows.push((entry.seqnum, entry.boot_id, entry.monotonic));
        }
    }
    rows.sort_unstable_by_key(|row| row.0);
    rows
}

#[test]
fn recovered_active_uses_effective_boot_clock_and_metadata() {
    let boot_a = uuid::Uuid::from_bytes([0xa; 16]);
    let boot_b = uuid::Uuid::from_bytes([0xb; 16]);
    for owner in [false, true] {
        let dir = TempDir::new().unwrap();
        let seqnum_id = seed_recovered_active(dir.path(), boot_a, owner);
        append_recovery_entries(dir.path(), boot_a, boot_b, owner);
        let machine_dir = dir.path().join(test_machine_id().as_simple().to_string());
        assert_eq!(
            collect_recovery_rows(&machine_dir, seqnum_id),
            [
                (1, boot_a, RECOVERY_OLD_MONOTONIC),
                (2, boot_a, RECOVERY_OLD_MONOTONIC + 1),
                (3, boot_b, 42),
                (4, boot_b, 43),
                (5, boot_b, 44),
                (6, boot_b, 45),
            ],
            "owner={owner}",
        );
    }
}
