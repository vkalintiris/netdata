// SPDX-License-Identifier: GPL-3.0-or-later
//! Startup recovery. Expectations follow `journalfile_load` and `datafile.c`; the same kinds of damage were given to the
//! C daemon (revision 6b3acfe8ab), which used the same files and wrote the same journals v2, also for a newest
//! datafile a day old. Where C deletes a file, it must still be here under another name.

mod common;

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;

use common::*;
use nd_dbengine::format::journal_v1;
use nd_dbengine::format::journal_v1::Damage;
use nd_dbengine::format::journal_v2::Rejected;
use nd_dbengine::format::recovery::{Event, PairError};
use nd_dbengine::format::{FileKind, MetricTable, TierDir};

const V1: FileKind = FileKind::Journal;
const V2: FileKind = FileKind::JournalV2;
const DATA: FileKind = FileKind::Datafile;

/// Two fixture pairs: an older indexed one and the newest one.
fn two() -> (tempfile::TempDir, TierDir) {
    tier(&[(1, "gorilla-tier0", true), (2, "raw-tier0", false)])
}

fn edit(dir: &TierDir, kind: FileKind, fileno: u32, change: impl FnOnce(&mut Vec<u8>)) {
    let path = dir.file(kind, fileno);
    let mut bytes = fs::read(&path).unwrap();
    change(&mut bytes);
    fs::write(path, bytes).unwrap();
}

fn files(dir: &TierDir, fileno: u32) -> [bool; 3] {
    [DATA, V1, V2].map(|kind| dir.file(kind, fileno).exists())
}

fn aside(dir: &TierDir) -> Vec<String> {
    let mut found = names(dir);
    found.retain(|n| n.contains(".invalid"));
    found
}

fn c_index() -> Vec<u8> {
    fixture("gorilla-tier0", V2)
}

#[test]
fn an_empty_directory_gets_its_first_pair() {
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path().join("dbengine"), true);
    dir.create().unwrap();
    let (state, table) = run(&dir, 0);
    assert_eq!(
        names(&dir),
        ["datafile-1-0000000001.ndf", "journalfile-1-0000000001.njf"]
    );
    assert_eq!((state.last_fileno, state.next_transaction_id), (1, 1));
    assert_eq!(state.disk_space(), 8192);
    assert!(table.0.is_empty() && state.events.is_empty() && state.first_time_s.is_none());

    // and it is readable again
    let (again, _) = run(&dir, 0);
    assert_eq!(again.datafiles.len(), 1);
    assert_eq!(again.next_transaction_id, 2);
}

#[test]
fn a_healthy_directory() {
    let (_temp, dir) = two();
    let (state, table) = run(&dir, 0);
    assert!(state.events.is_empty(), "{:?}", state.events);
    assert_eq!(state.last_fileno, 2);
    assert_eq!(state.first_time_s, Some(FIRST));

    let [old, new] = &state.datafiles[..] else {
        panic!("two datafiles")
    };
    assert!(old.is_sealed() && !new.is_sealed());
    assert_eq!(
        (old.samples, old.samples_estimated, old.replayed),
        (872, false, false)
    );
    assert_eq!((old.position, old.journal_position), (8192, 8192));
    assert_eq!(old.disk_space(), 8192 + 8192 + 4864);
    assert_eq!(
        (new.open_pages.len(), new.samples, new.replayed),
        (8, 8 * 29, true)
    );
    assert_eq!(table.0.len(), 16);
    let metric = table.0[&plain()];
    assert_eq!(
        (
            metric.first_time_s,
            metric.last_time_s,
            metric.update_every_s
        ),
        (FIRST, FIRST + 108, 1)
    );
}

#[test]
fn a_replayed_journal_is_indexed_as_c_indexes_it() {
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    let (state, _) = run(&dir, 0);
    assert_eq!(state.events, [Event::JournalV2Written(1)]);
    assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), c_index());
    assert!(state.datafiles[0].open_pages.is_empty());
    assert_eq!(state.next_transaction_id, 2);

    // and the same for the newest datafile, once it is a day old
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false)]);
    let mut table = MetricTable::default();
    let mut options = options(0);
    options.now_s = FIRST + 200_000;
    let state = nd_dbengine::format::recover(&dir, options, &mut table).unwrap();
    assert_eq!(state.events, [Event::JournalV2Written(1)]);
    assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), c_index());
    assert_eq!(state.last_fileno, 2);
    assert_eq!(files(&dir, 2), [true, true, false]);
}

#[test]
fn files_without_a_datafile_and_unknown_files() {
    let (_temp, dir) = two();
    fs::write(dir.path().join("journalfile-1-0000000009.njf"), []).unwrap();
    fs::write(dir.path().join("journalfile-1-0000000009.njfv2"), []).unwrap();
    fs::write(dir.path().join("datafile-1-3.ndf"), []).unwrap();
    let (state, _) = run(&dir, 0);
    assert_eq!(
        state.events,
        [
            Event::UnknownFile("datafile-1-3.ndf".into()),
            Event::OrphanJournalSetAside(9, V1),
            Event::OrphanJournalSetAside(9, V2),
        ]
    );
    assert!(dir.path().join("datafile-1-3.ndf").exists());
    let kept = [
        "journalfile-1-0000000009.njf.invalid",
        "journalfile-1-0000000009.njfv2.invalid",
    ];
    assert_eq!(aside(&dir), kept);

    // the next start leaves them alone, and a second file of that number does not replace the first
    fs::write(dir.path().join("journalfile-1-0000000009.njf"), [1]).unwrap();
    run(&dir, 0);
    assert_eq!(
        aside(&dir),
        [kept[0], "journalfile-1-0000000009.njf.invalid-2", kept[1]]
    );
}

#[test]
fn a_bad_datafile_takes_its_pair_with_it() {
    for damage in [
        (|d: &mut Vec<u8>| d[0] ^= 1) as fn(&mut Vec<u8>),
        |d| d[48] = 2,
        |d| d.truncate(100),
    ] {
        let (_temp, dir) = two();
        edit(&dir, DATA, 1, damage);
        let (state, _) = run(&dir, 0);
        assert_eq!(
            state.events,
            [Event::PairSetAside(1, PairError::DatafileInvalid)]
        );
        assert_eq!(files(&dir, 1), [false; 3]);
        assert_eq!(aside(&dir).len(), 3);
        assert_eq!(state.datafiles.len(), 1);
    }
}

#[test]
fn the_journal_of_an_indexed_datafile() {
    // missing or with a bad superblock: the index is enough
    let (_temp, dir) = two();
    fs::remove_file(dir.file(V1, 1)).unwrap();
    assert!(run(&dir, 0).0.events.is_empty());

    let (_temp, dir) = two();
    edit(&dir, V1, 1, |j| j[0] ^= 1);
    assert!(run(&dir, 0).0.events.is_empty());

    // too short to be a journal: C drops the pair, index and all
    for length in [0, 100] {
        let (_temp, dir) = two();
        edit(&dir, V1, 1, |j| j.truncate(length));
        let (state, _) = run(&dir, 0);
        assert!(
            state
                .events
                .contains(&Event::PairSetAside(1, PairError::JournalInvalid))
        );
        assert_eq!(files(&dir, 1), [false; 3]);
    }
}

#[test]
fn a_datafile_without_a_usable_journal() {
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    fs::remove_file(dir.file(V1, 1)).unwrap();
    let (state, _) = run(&dir, 0);
    let missing = PairError::JournalUnreadable(std::io::ErrorKind::NotFound);
    assert_eq!(state.events, [Event::PairSetAside(1, missing)]);
    assert_eq!(files(&dir, 1), [false; 3]);

    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false)]);
    edit(&dir, V1, 1, |j| j[0] ^= 1);
    let (state, _) = run(&dir, 0);
    assert_eq!(
        state.events,
        [Event::PairSetAside(1, PairError::JournalInvalid)]
    );
    // numbering starts over when nothing is left
    assert_eq!(state.last_fileno, 1);
    assert_eq!(files(&dir, 1), [true, true, false]);
}

#[test]
fn an_unusable_index_is_rebuilt_from_the_journal() {
    for (damage, reason) in [
        // the file asks for it
        (
            (|v: &mut Vec<u8>| v[0..4].copy_from_slice(&0x0023_0317u32.to_le_bytes()))
                as fn(&mut Vec<u8>),
            Rejected::Rebuild,
        ),
        (
            |v| v[0..4].copy_from_slice(&0x0223_0317u32.to_le_bytes()),
            Rejected::Skip,
        ),
        // header, then extent list
        (|v| v[24] ^= 1, Rejected::Invalid),
        (|v| v[4096] ^= 1, Rejected::Invalid),
        // metric list: found only while filling the registry
        (|v| v[4096 + 16 + 4 + 20] ^= 1, Rejected::Invalid),
        (|v| v.truncate(60), Rejected::Invalid),
    ] {
        let (_temp, dir) = two();
        edit(&dir, V2, 1, damage);
        let bad = fs::read(dir.file(V2, 1)).unwrap();
        let (state, table) = run(&dir, 0);
        let mut expected = vec![
            Event::JournalV2Rejected(1, reason),
            Event::JournalV2Written(1),
        ];
        if reason == Rejected::Invalid {
            expected.insert(1, Event::JournalV2SetAside(1));
            let kept = dir.path().join(&aside(&dir)[0]);
            assert_eq!(fs::read(kept).unwrap(), bad);
        }
        assert_eq!(state.events, expected);
        assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), c_index());
        assert_eq!(table.0.len(), 16);
        assert_eq!(state.datafiles[0].rejected_v2_size, 0);
    }
}

#[test]
fn page_lists_are_only_checked_on_request() {
    let (_temp, dir) = two();
    let pages = u32::from_le_bytes(c_index()[44..48].try_into().unwrap()) as usize;
    edit(&dir, V2, 1, |v| v[pages + 30] ^= 1);
    assert!(run(&dir, 0).0.events.is_empty());

    let mut checking = options(0);
    checking.journal_integrity_check = true;
    let state = nd_dbengine::format::recover(&dir, checking, &mut MetricTable::default()).unwrap();
    assert_eq!(
        state.events[0],
        Event::JournalV2Rejected(1, Rejected::Invalid)
    );
    assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), c_index());
}

#[test]
fn torn_and_damaged_journals() {
    // a trailing partial block makes the recorded size wrong: replayed and indexed again
    let (_temp, dir) = two();
    edit(&dir, V1, 1, |j| j.extend([7; 100]));
    let (state, _) = run(&dir, 0);
    assert_eq!(
        state.events,
        [
            Event::JournalV2Rejected(1, Rejected::Invalid),
            Event::JournalV2SetAside(1),
            Event::JournalV2Written(1)
        ]
    );
    assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), c_index());

    // a damaged record is skipped, and with nothing left there is no index
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    edit(&dir, V1, 1, |j| j[4096 + 40] ^= 1);
    let (state, _) = run(&dir, 0);
    assert_eq!(
        state.events,
        [Event::JournalDamaged(1, Damage::Checksum(4096))]
    );
    assert_eq!(files(&dir, 1), [true, true, false]);
    assert_eq!(state.datafiles[0].samples, 0);
}

#[test]
fn only_the_newest_datafile_is_lost() {
    let (_temp, dir) = two();
    edit(&dir, DATA, 2, |d| d[0] ^= 1);
    let (state, _) = run(&dir, 0);
    assert_eq!(
        state.events,
        [Event::PairSetAside(2, PairError::DatafileInvalid)]
    );
    // no new pair: the older one is sealed and the first write rotates
    assert_eq!((state.datafiles.len(), state.last_fileno), (1, 2));
    assert!(state.datafiles[0].is_sealed());
}

/// C bounds end times by `max_acceptable_collected_time`, one second past the clock, and drops what is later. Here
/// the real times are kept, and what is later is said. The fixtures end at `FIRST + 108`.
#[test]
fn a_sample_stamped_a_second_ahead_is_not_ahead() {
    let (_temp, dir) = two();
    let mut real = MetricTable::default();
    nd_dbengine::format::recover(&dir, options(0), &mut real).unwrap();

    for (ahead, said) in [(1, false), (2, true)] {
        let mut options = options(0);
        options.now_s = FIRST + 108 - ahead;

        let (_temp, dir) = tier(&[(1, "gorilla-tier0", false)]);
        let mut table = MetricTable::default();
        let state = nd_dbengine::format::recover(&dir, options, &mut table).unwrap();
        assert_eq!(table.0[&plain()].last_time_s, FIRST + 108);
        assert_eq!(state.datafiles[0].open_pages.len(), 8);
        let found = state
            .events
            .iter()
            .any(|e| matches!(e, Event::PagesAhead { .. }));
        assert_eq!(found, said);

        // also from a journal v2
        let (_temp, dir) = two();
        let mut table = MetricTable::default();
        nd_dbengine::format::recover(&dir, options, &mut table).unwrap();
        assert_eq!(table.0[&plain()], real.0[&plain()]);
    }
}

/// Nothing tells a clock that is behind now from one that was ahead when the samples were written: they are indexed,
/// and nothing is left out for a later start.
#[test]
fn pages_ahead_of_the_clock_are_indexed_like_the_others() {
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    let mut behind = options(0);
    behind.now_s = FIRST - 100 * 365 * 86_400;
    let state = nd_dbengine::format::recover(&dir, behind, &mut MetricTable::default()).unwrap();
    assert_eq!(
        state.events,
        [
            Event::PagesAhead {
                fileno: 1,
                count: 8
            },
            Event::JournalV2Written(1),
            Event::PagesAhead {
                fileno: 2,
                count: 8
            },
        ]
    );
    assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), c_index());
}

/// Damage is the same at every start: it is indexed around, so that it is seen only once.
#[test]
fn rejected_pages_are_reported_and_do_not_keep_the_file_from_being_indexed() {
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    edit(&dir, V1, 1, |bytes| {
        let mut transactions = Vec::new();
        journal_v1::replay(
            bytes.len() as u64,
            |position, buffer| {
                let rest = &bytes[position as usize..];
                let read = rest.len().min(buffer.len());
                buffer[..read].copy_from_slice(&rest[..read]);
                Ok(read)
            },
            |transaction| transactions.push(transaction),
        );
        {
            let descriptor = &mut transactions[0].descriptors[0];
            descriptor.page_type = 99;
        }
        bytes.truncate(4096);
        transactions.iter().for_each(|t| bytes.extend(t.encode()));
    });
    let (state, _) = run(&dir, 0);
    assert!(
        matches!(state.events[0], Event::PagesRejected { fileno: 1, .. }),
        "{:?}",
        state.events
    );
    assert!(files(&dir, 1)[2], "{:?}", state.events);
}

#[test]
fn a_journal_v2_that_cannot_be_read_is_reported() {
    // a directory under its name cannot be read; it makes way for the index of the journal v1
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    fs::create_dir(dir.file(V2, 1)).unwrap();
    let (state, table) = run(&dir, 0);
    assert_eq!(
        state.events[0],
        Event::JournalV2Unreadable(1, ErrorKind::InvalidData)
    );
    assert_eq!(state.events[1], Event::JournalV2Written(1));
    assert_eq!(aside(&dir), ["journalfile-1-0000000001.njfv2.invalid"]);
    assert!(table.0.contains_key(&plain()));

    // a link to itself cannot even be looked at
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    symlink(dir.file(V2, 1), dir.file(V2, 1)).unwrap();
    let (state, _) = run(&dir, 0);
    assert!(matches!(
        state.events[0],
        Event::JournalV2Unreadable(1, kind) if kind != ErrorKind::NotFound
    ));
}

/// A file that cannot be moved keeps its number, so that a new pair does not overwrite it.
#[test]
fn files_that_cannot_be_moved_are_not_overwritten() {
    if !without_rights("files_that_cannot_be_moved_are_not_overwritten") {
        return;
    }
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false)]);
    edit(&dir, DATA, 1, |d| d[0] ^= 1);
    let bad = fs::read(dir.file(DATA, 1)).unwrap();
    let writable = fs::metadata(dir.path()).unwrap().permissions();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let mut table = MetricTable::default();
    let result = nd_dbengine::format::recover(&dir, options(0), &mut table);
    fs::set_permissions(dir.path(), writable).unwrap();
    assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
    assert_eq!(fs::read(dir.file(DATA, 1)).unwrap(), bad);
}

/// The newest datafile is a day old, so new samples need a new pair. The directory takes no new files.
#[test]
fn a_pair_that_cannot_be_created_is_reported() {
    if !without_rights("a_pair_that_cannot_be_created_is_reported") {
        return;
    }
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false)]);
    let writable = fs::metadata(dir.path()).unwrap().permissions();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let mut options = options(0);
    options.now_s = FIRST + 200_000;
    let state = nd_dbengine::format::recover(&dir, options, &mut MetricTable::default());
    fs::set_permissions(dir.path(), writable).unwrap();
    let state = state.unwrap();
    assert_eq!(
        state.events.last(),
        Some(&Event::PairNotCreated(2, ErrorKind::PermissionDenied))
    );
    assert_eq!((state.datafiles.len(), state.last_fileno), (1, 1));
}

#[test]
fn journals_without_any_datafile_are_not_overwritten() {
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path(), false);
    fs::write(dir.file(V1, 1), fixture("raw-tier0", V1)).unwrap();
    fs::write(dir.file(V2, 1), c_index()).unwrap();
    let (state, _) = run(&dir, 0);
    assert_eq!(
        state.events,
        [
            Event::OrphanJournalSetAside(1, V1),
            Event::OrphanJournalSetAside(1, V2),
        ]
    );
    let kept = |name: &str| fs::read(dir.path().join(name)).unwrap();
    assert_eq!(
        kept("journalfile-1-0000000001.njf.invalid"),
        fixture("raw-tier0", V1)
    );
    assert_eq!(kept("journalfile-1-0000000001.njfv2.invalid"), c_index());
    assert_eq!(state.last_fileno, 1);
    assert_eq!(files(&dir, 1), [true, true, false]);
}

/// The directory takes no renames and no new files, but the files in it can still be written.
#[test]
fn an_invalid_index_that_cannot_be_moved_is_not_overwritten() {
    if !without_rights("an_invalid_index_that_cannot_be_moved_is_not_overwritten") {
        return;
    }
    // found invalid before the replay, and found invalid while filling the registry
    for at in [24, 4096 + 16 + 4 + 20] {
        let (_temp, dir) = two();
        edit(&dir, V2, 1, |v| v[at] ^= 1);
        fs::write(dir.path().join("journalfile-1-0000000009.njf"), [1]).unwrap();
        let bad = fs::read(dir.file(V2, 1)).unwrap();
        let writable = fs::metadata(dir.path()).unwrap().permissions();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let mut table = MetricTable::default();
        let state = nd_dbengine::format::recover(&dir, options(0), &mut table);
        fs::set_permissions(dir.path(), writable).unwrap();
        let state = state.unwrap();

        assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), bad);
        assert!(
            state
                .events
                .iter()
                .any(|e| matches!(e, Event::JournalV2NotWritten(1, _)))
        );
        let old = &state.datafiles[0];
        assert_eq!(old.open_pages.len(), 8);
        assert_eq!(old.rejected_v2_size, bad.len() as u64);
        // the orphan stays too, so the next pair goes after it
        assert_eq!(state.last_fileno, 9);
    }
}

/// Runs the test `name` again under strace, which fails every rename. Unlike a read-only directory this leaves
/// creating and removing files possible. True in that second run; false in the first, also where strace cannot trace.
fn renames_fail(name: &str) -> bool {
    const CHILD: &str = "ND_TEST_RENAMES_FAIL";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let strace = || {
        let mut command = Command::new("strace");
        command.args(["-f", "-qq", "-o", "/dev/null"]);
        command.args(["-e", "inject=rename,renameat,renameat2:error=EPERM"]);
        command
    };
    if !strace().arg("true").status().is_ok_and(|s| s.success()) {
        eprintln!("{name}: skipped, strace is not usable here");
        return false;
    }
    let status = strace()
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success(), "{name} with failing renames");
    false
}

#[test]
fn an_invalid_index_that_cannot_be_moved_is_not_removed() {
    if !renames_fail("an_invalid_index_that_cannot_be_moved_is_not_removed") {
        return;
    }
    // a damaged metric list, and a journal v1 with no page left to index
    let (_temp, dir) = two();
    edit(&dir, V2, 1, |v| v[4096 + 16 + 4 + 20] ^= 1);
    edit(&dir, V1, 1, |j| j[4096 + 40] ^= 1);
    let bad = fs::read(dir.file(V2, 1)).unwrap();
    let (state, _) = run(&dir, 0);
    assert!(state.events.contains(&Event::NotRebuilt(1)));
    assert_eq!(fs::read(dir.file(V2, 1)).unwrap(), bad);
    assert_eq!(state.datafiles[0].rejected_v2_size, bad.len() as u64);
}

#[test]
fn a_new_pair_skips_the_number_of_an_orphan_that_cannot_be_moved() {
    if !renames_fail("a_new_pair_skips_the_number_of_an_orphan_that_cannot_be_moved") {
        return;
    }
    let (_temp, dir) = two();
    fs::write(dir.file(V1, 3), [1]).unwrap();
    // the newest datafile is a day old, so recovery creates a pair
    let mut options = options(0);
    options.now_s = FIRST + 200_000;
    let state = nd_dbengine::format::recover(&dir, options, &mut MetricTable::default()).unwrap();
    assert_eq!(fs::read(dir.file(V1, 3)).unwrap(), [1]);
    assert_eq!(state.last_fileno, 4);
    assert_eq!(files(&dir, 4), [true, true, false]);
}

/// Permissions, a full table of open files or a disk with errors may be better at the next start.
#[test]
fn a_pair_that_cannot_be_read_for_now_is_left_where_it_is() {
    if !without_rights("a_pair_that_cannot_be_read_for_now_is_left_where_it_is") {
        return;
    }
    for kind in [DATA, V1] {
        for newest in [false, true] {
            let (_temp, dir) = tier(&[(4, "gorilla-tier0", false), (7, "raw-tier0", false)]);
            let fileno = if newest { 7 } else { 4 };
            let path = dir.file(kind, fileno);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
            let (state, _) = run(&dir, 0);
            let denied = ErrorKind::PermissionDenied;
            let error = match kind {
                DATA => PairError::DatafileUnreadable(denied),
                _ => PairError::JournalUnreadable(denied),
            };
            assert!(state.events.contains(&Event::PairLeftOut(fileno, error)));
            assert_eq!(aside(&dir), [] as [String; 0]);
            assert!(files(&dir, fileno)[0] && files(&dir, fileno)[1]);
            assert!(state.datafiles.iter().all(|file| file.fileno != fileno));
            // new samples go behind it
            if newest {
                assert_eq!(state.datafiles.last().unwrap().fileno, 8);
            }

            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let (state, table) = run(&dir, 0);
            assert!(state.datafiles.iter().any(|file| file.fileno == fileno));
            assert!(table.0.contains_key(&plain()));
        }
    }
}

#[test]
fn a_tier_whose_files_cannot_be_read_numbers_its_new_one_above_them() {
    if !without_rights("a_tier_whose_files_cannot_be_read_numbers_its_new_one_above_them") {
        return;
    }
    let (_temp, dir) = tier(&[(4, "gorilla-tier0", false)]);
    let path = dir.file(DATA, 4);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
    let (state, _) = run(&dir, 0);
    assert_eq!((state.datafiles.len(), state.last_fileno), (1, 5));
    assert_eq!(files(&dir, 4), [true, true, false]);
}

#[test]
fn an_index_that_cannot_be_read_for_now_is_neither_replaced_nor_moved() {
    if !without_rights("an_index_that_cannot_be_read_for_now_is_neither_replaced_nor_moved") {
        return;
    }
    let (_temp, dir) = two();
    let path = dir.file(V2, 1);
    let index = fs::read(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o0)).unwrap();
    // the journal v1 has the same
    let (state, table) = run(&dir, 0);
    assert!(table.0.contains_key(&plain()));
    assert!(!state.datafiles[0].may_index());
    assert_eq!(aside(&dir), [] as [String; 0]);
    // without it the index may be the only one that is good
    edit(&dir, V1, 1, |journal| journal.truncate(100));
    let (state, _) = run(&dir, 0);
    let left = Event::PairLeftOut(1, PairError::JournalInvalid);
    assert!(state.events.contains(&left), "{:?}", state.events);
    assert_eq!(aside(&dir), [] as [String; 0]);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), index);
}
