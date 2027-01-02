// SPDX-License-Identifier: GPL-3.0-or-later
//! Permissions, limits, links and `/dev/full`.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use nd_base::now_s;
use nd_dbengine::EngineConfig;
use nd_dbengine::format::recovery::{Event, PairError};
use nd_dbengine::format::{MetricTable, TierDir, recover};
use nd_test::{ThisTest, this_test};

use crate::fixtures::*;
use crate::support::*;

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn permissions_count() -> bool {
    let temp = tempfile::tempdir().unwrap();
    let locked = temp.path().join("locked");
    fs::write(&locked, "").unwrap();
    set_mode(&locked, 0o000);
    fs::File::open(&locked).is_err()
}

/// Runs `test` where permissions count. They do not for root, which on Linux can start a process that lacks this right.
fn without_rights(this: ThisTest, test: impl FnOnce()) {
    if permissions_count() {
        return test();
    }
    #[cfg(target_os = "linux")]
    this.alone(drop_rights, || {
        assert!(permissions_count(), "the right is still there");
        test();
    });
    #[cfg(not(target_os = "linux"))]
    {
        let _ = this;
        let _ = nd_test::has("user for whom permissions count", false);
    }
}

#[cfg(target_os = "linux")]
fn drop_rights(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    const CAP_DAC_OVERRIDE: libc::c_ulong = 1;
    const CAP_DAC_READ_SEARCH: libc::c_ulong = 2;

    // SAFETY: between fork and exec it only makes system calls. What root gets at the exec is limited by this set.
    unsafe {
        command.pre_exec(|| {
            for right in [CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH] {
                if libc::prctl(libc::PR_CAPBSET_DROP, right, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

/// From now on this process cannot write files that are larger, so it must be one of its own.
fn limit_files(bytes: libc::rlim_t) {
    let limit = libc::rlimit {
        rlim_cur: bytes,
        rlim_max: bytes,
    };
    // SAFETY: the calls get numbers, and a structure that lives as long as the call
    unsafe {
        // then a write has an error, and does not end the process
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
}

/// A file that cannot be moved keeps its number, so that a new pair does not overwrite it.
#[test]
fn files_that_cannot_be_moved_are_not_overwritten() {
    without_rights(this_test!(), || {
        let (_temp, dir) = tier(&[(1, "gorilla-tier0", false)]);
        edit(&dir, DATA, 1, |d| d[0] ^= 1);
        let bad = fs::read(dir.file(DATA, 1)).unwrap();
        let writable = fs::metadata(dir.path()).unwrap().permissions();
        set_mode(dir.path(), 0o555);
        let mut table = MetricTable::default();
        let result = recover(&dir, options(0), &mut table);
        fs::set_permissions(dir.path(), writable).unwrap();
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(fs::read(dir.file(DATA, 1)).unwrap(), bad);
    });
}

/// The newest datafile is a day old, so new samples need a new pair. The directory takes no new files.
#[test]
fn a_pair_that_cannot_be_created_is_reported() {
    without_rights(this_test!(), || {
        let (_temp, dir) = tier(&[(1, "gorilla-tier0", false)]);
        let writable = fs::metadata(dir.path()).unwrap().permissions();
        set_mode(dir.path(), 0o555);
        let mut options = options(0);
        options.now_s = FIRST + 200_000;
        let state = recover(&dir, options, &mut MetricTable::default());
        fs::set_permissions(dir.path(), writable).unwrap();
        let state = state.unwrap();
        assert_eq!(
            state.events.last(),
            Some(&Event::PairNotCreated(2, ErrorKind::PermissionDenied))
        );
        assert_eq!((state.datafiles.len(), state.last_fileno), (1, 1));
    });
}

/// The directory takes no renames and no new files, but the files in it can still be written.
#[test]
fn an_invalid_index_that_cannot_be_moved_is_not_overwritten() {
    without_rights(this_test!(), || {
        // found invalid before the replay, and found invalid while filling the registry
        for at in [24, 4096 + 16 + 4 + 20] {
            let (_temp, dir) = two();
            edit(&dir, V2, 1, |v| v[at] ^= 1);
            fs::write(dir.path().join("journalfile-1-0000000009.njf"), [1]).unwrap();
            let bad = fs::read(dir.file(V2, 1)).unwrap();
            let writable = fs::metadata(dir.path()).unwrap().permissions();
            set_mode(dir.path(), 0o555);
            let mut table = MetricTable::default();
            let state = recover(&dir, options(0), &mut table);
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
    });
}

/// Permissions, a full table of open files or a disk with errors may be better at the next start.
#[test]
fn a_pair_that_cannot_be_read_for_now_is_left_where_it_is() {
    without_rights(this_test!(), || {
        for kind in [DATA, V1] {
            for newest in [false, true] {
                let (_temp, dir) = tier(&[(4, "gorilla-tier0", false), (7, "raw-tier0", false)]);
                let fileno = if newest { 7 } else { 4 };
                let path = dir.file(kind, fileno);
                set_mode(&path, 0o0);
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

                set_mode(&path, 0o600);
                let (state, table) = run(&dir, 0);
                assert!(state.datafiles.iter().any(|file| file.fileno == fileno));
                assert!(table.0.contains_key(&plain()));
            }
        }
    });
}

#[test]
fn a_tier_whose_files_cannot_be_read_numbers_its_new_one_above_them() {
    without_rights(this_test!(), || {
        let (_temp, dir) = tier(&[(4, "gorilla-tier0", false)]);
        let path = dir.file(DATA, 4);
        set_mode(&path, 0o0);
        let (state, _) = run(&dir, 0);
        assert_eq!((state.datafiles.len(), state.last_fileno), (1, 5));
        assert_eq!(files(&dir, 4), [true, true, false]);
    });
}

#[test]
fn an_index_that_cannot_be_read_for_now_is_neither_replaced_nor_moved() {
    without_rights(this_test!(), || {
        let (_temp, dir) = two();
        let path = dir.file(V2, 1);
        let index = fs::read(&path).unwrap();
        set_mode(&path, 0o0);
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
        set_mode(&path, 0o600);
        assert_eq!(fs::read(&path).unwrap(), index);
    });
}

/// `/dev/full` answers every write with `ENOSPC`. macOS has no such device.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_pair_that_the_disk_does_not_take_leaves_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path(), false);
    for kind in [DATA, V1] {
        symlink("/dev/full", dir.file(kind, 1)).unwrap();
        let error = nd_dbengine::format::files::create_pair(&dir, 1).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::StorageFull);
        assert!(names(&dir).is_empty());
    }
}

#[test]
fn a_directory_that_takes_no_files_stops_nothing() {
    without_rights(this_test!(), || {
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier) = open(config(temp.path(), &[quota(100 << 20)]));
        let dir = temp.path().join("dbengine");
        set_mode(&dir, 0o500);
        let start = now_s() - 50_000;
        store(&mut an_extent(&tier), start..start + 10_000, noise);
        engine.flush();
        // the file that is there grows past its size
        let statistics = engine.statistics();
        assert_eq!(
            (statistics.tiers[0].files, statistics.tiers[0].pages_lost),
            (1, 0)
        );
        assert_eq!(values(&tier, 5, 0, i64::MAX).len(), 10_000);
        set_mode(&dir, 0o700);
    });
}

#[test]
fn an_extent_that_cannot_be_written_goes_to_the_next_file() {
    nd_test::alone!(|| {
        // files want to grow to 512 KiB, and cannot
        limit_files(400 << 10);
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier) = open(EngineConfig {
            pages_per_extent: 30,
            ..config(temp.path(), &[quota(40 << 20)])
        });
        let start = now_s() - 50_000;
        store(&mut an_extent(&tier), start..start + 10_000, sample);
        engine.flush();
        let statistics = engine.statistics().tiers[0];
        assert!(statistics.write_errors > 1, "{statistics:?}");
        assert_eq!(statistics.pages_lost, 0, "{statistics:?}");
        for n in 0..METRICS {
            assert_eq!(check(&tier, n, 0, i64::MAX, "limited"), 10_000);
        }
        drop((engine, tier));
        // the pairs that dropped a write are read like all others
        let (engine, tier) = open(config(temp.path(), &[quota(40 << 20)]));
        for n in 0..METRICS {
            assert_eq!(check(&tier, n, 0, i64::MAX, "after the restart"), 10_000);
        }
        assert!(engine.statistics().tiers[0].files > 3);
    });
}

#[test]
fn a_disk_that_takes_nothing_loses_the_samples_and_nothing_else() {
    nd_test::alone!(|| {
        // enough for a new pair, and for nothing in it
        limit_files(8 << 10);
        let temp = tempfile::tempdir().unwrap();
        let (engine, tier) = open(config(temp.path(), &[quota(40 << 20)]));
        let start = now_s() - 50_000;
        store(&mut an_extent(&tier), start..start + 5000, sample);
        engine.flush();
        // they stay in memory as long as there is room
        assert_eq!(engine.statistics().tiers[0].pages_lost, 0);
        assert_eq!(check(&tier, 1, 0, i64::MAX, "waiting"), 5000);
        engine.shutdown();
        let statistics = engine.statistics();
        let tier_statistics = statistics.tiers[0];
        assert!(tier_statistics.pages_lost > 400, "{statistics:?}");
        assert_eq!(statistics.dirty_bytes, 0);
        // failed pairs do not pile up
        assert!(tier_statistics.files <= 1, "{statistics:?}");
        assert!(tier.metric(&id(1)).is_none());
    });
}

/// A link to itself cannot even be looked at.
#[test]
fn an_index_that_is_a_loop_of_links_is_reported() {
    let (_temp, dir) = tier(&[(1, "gorilla-tier0", false), (2, "raw-tier0", false)]);
    symlink(dir.file(V2, 1), dir.file(V2, 1)).unwrap();
    let (state, _) = run(&dir, 0);
    assert!(matches!(
        state.events[0],
        Event::JournalV2Unreadable(1, kind) if kind != ErrorKind::NotFound
    ));
}
