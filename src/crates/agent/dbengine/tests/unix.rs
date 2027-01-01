// SPDX-License-Identifier: GPL-3.0-or-later
//! What happens when the system refuses something: cases that only Unix lets a test set up, with permissions, limits,
//! links, `/dev/full` and strace.

#![cfg(unix)]

mod common;

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use common::*;
use nd_base::Seconds;
use nd_dbengine::EngineConfig;
use nd_dbengine::format::files::create_pair;
use nd_dbengine::format::recovery::{Event, PairError};
use nd_dbengine::format::{FileKind, MetricTable, TierDir};
use nd_storage::Tier;

/// Set for a second process with one of these tests: the directory of its database.
const DIR: &str = "ND_TEST_LIMITED";

/// Runs the test `name` where permissions stop it. Root may ignore them: it runs the test again in a second process
/// that lost this right, on Linux. True where the case is to be run.
fn without_rights(name: &str) -> bool {
    let temp = tempfile::tempdir().unwrap();
    let locked = temp.path().join("locked");
    std::fs::write(&locked, "").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&locked).is_err() {
        return true;
    }
    #[cfg(target_os = "linux")]
    run_again(name);
    #[cfg(not(target_os = "linux"))]
    eprintln!("{name}: not run, root cannot give up this right here");
    false
}

/// A second process with the test `name`, without the right to ignore permissions.
#[cfg(target_os = "linux")]
fn run_again(name: &str) {
    use std::os::unix::process::CommandExt;

    /// Set for the second process.
    const AGAIN: &str = "ND_TEST_WITHOUT_RIGHTS";
    const CAP_DAC_OVERRIDE: libc::c_ulong = 1;
    const CAP_DAC_READ_SEARCH: libc::c_ulong = 2;

    assert!(
        std::env::var_os(AGAIN).is_none(),
        "{name}: the right to ignore permissions is still there"
    );
    let mut again = std::process::Command::new(std::env::current_exe().unwrap());
    again.args(["--exact", name, "--nocapture"]).env(AGAIN, "1");
    // SAFETY: between fork and exec it only makes system calls. What root gets at the exec is limited by this set.
    unsafe {
        again.pre_exec(|| {
            for right in [CAP_DAC_OVERRIDE, CAP_DAC_READ_SEARCH] {
                if libc::prctl(libc::PR_CAPBSET_DROP, right, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let output = again.output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    // a name that is not that of the test would run none, and pass
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{name} without the rights of root: {text}{errors}"
    );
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

/// A write that fails leaves no file behind. `/dev/full` answers every write with `ENOSPC`.
#[test]
fn failed_writes_leave_nothing() {
    if !Path::new("/dev/full").exists() {
        eprintln!("failed_writes_leave_nothing: not run, macOS has no such device");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = TierDir::new(temp.path(), false);
    for kind in [FileKind::Datafile, FileKind::Journal] {
        std::os::unix::fs::symlink("/dev/full", dir.file(kind, 1)).unwrap();
        let error = create_pair(&dir, 1).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
        assert!(names(&dir).is_empty());
    }
}

#[test]
fn a_directory_that_takes_no_files_stops_nothing() {
    if !without_rights("a_directory_that_takes_no_files_stops_nothing") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (engine, tier) = open(config(temp.path(), &[quota(100 << 20)]));
    let dir = temp.path().join("dbengine");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    let start = now() - 50_000;
    let mut collectors: Vec<_> = (0..109).map(|n| collect(&tier, n, 1)).collect();
    for time in start..start + 10_000 {
        for (n, collector) in collectors.iter_mut().enumerate() {
            collector.store(gauge(time, ((time * 7919 + n as i64) % 9_999_991) as f64));
        }
    }
    engine.flush();
    // the file that is there grows past its size
    let statistics = engine.statistics();
    assert_eq!(
        (statistics.tiers[0].files, statistics.tiers[0].pages_lost),
        (1, 0)
    );
    assert_eq!(values(&tier, 5, 0, i64::MAX).len(), 10_000);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Runs a test of this file again in a process that cannot write files larger than `blocks` KiB.
fn with_file_limit(test: &str, dir: &Path, blocks: u32) {
    let output = Command::new("bash")
        .args([
            "-c",
            "trap '' XFSZ; ulimit -f \"$1\"; shift; exec \"$@\"",
            "bash",
        ])
        .arg(blocks.to_string())
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(DIR, dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}");
}

fn collect_much(tier: &Arc<dyn Tier>, start: Seconds, seconds: Seconds) {
    let mut collectors: Vec<_> = (0..109).map(|n| (n, collect(tier, n, 1))).collect();
    for time in start..start + seconds {
        for (n, collector) in &mut collectors {
            collector.store(gauge(time, sample(*n, time)));
        }
    }
}

#[test]
fn an_extent_that_cannot_be_written_goes_to_the_next_file() {
    if let Ok(dir) = std::env::var(DIR) {
        // files want to grow to 512 KiB, and cannot
        let (engine, tier) = open(EngineConfig {
            pages_per_extent: 30,
            ..config(dir, &[quota(40 << 20)])
        });
        let start = now() - 50_000;
        collect_much(&tier, start, 10_000);
        engine.flush();
        let statistics = engine.statistics().tiers[0];
        assert!(statistics.write_errors > 1, "{statistics:?}");
        assert_eq!(statistics.pages_lost, 0, "{statistics:?}");
        for n in 0..109 {
            assert_eq!(check(&tier, n, 0, i64::MAX, "limited"), 10_000);
        }
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let test = "an_extent_that_cannot_be_written_goes_to_the_next_file";
    with_file_limit(test, temp.path(), 400);
    // the pairs that dropped a write are read like all others
    let (engine, tier) = open(config(temp.path(), &[quota(40 << 20)]));
    for n in 0..109 {
        assert_eq!(check(&tier, n, 0, i64::MAX, "after the restart"), 10_000);
    }
    assert!(engine.statistics().tiers[0].files > 3);
}

#[test]
fn a_disk_that_takes_nothing_loses_the_samples_and_nothing_else() {
    if let Ok(dir) = std::env::var(DIR) {
        // enough for a new pair, and for nothing in it
        let (engine, tier) = open(config(dir, &[quota(40 << 20)]));
        let start = now() - 50_000;
        collect_much(&tier, start, 5000);
        let mut collector = collect(&tier, 5000, 1);
        for time in start..start + 100 {
            collector.store(gauge(time, sample(5000, time)));
        }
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
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let test = "a_disk_that_takes_nothing_loses_the_samples_and_nothing_else";
    with_file_limit(test, temp.path(), 8);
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
