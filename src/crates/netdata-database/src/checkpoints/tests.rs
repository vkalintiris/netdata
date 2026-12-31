// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use std::{
    fs,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const PATIENCE: Duration = Duration::from_secs(10);

/// A file with a table, and the connection that writes it. SQLite copies nothing by itself.
fn open(directory: &TempDir) -> (Arc<File>, Writer) {
    let file = File::new(directory.path().join("a.db"));
    let writer = file.write().expect("a file");
    writer.set_up(1, None).expect("settings");
    let work = writer.work();
    work.run_once("PRAGMA wal_autocheckpoint=0").expect("off");
    work.run_once("CREATE TABLE t (a)").expect("a table");
    drop(work);
    (file, writer)
}

fn start(file: &Arc<File>) -> Arc<Checkpoints> {
    Checkpoints::start(file).expect("a thread").expect("a log")
}

fn asked(checkpoints: &Checkpoints) -> u64 {
    turn(&checkpoints.state).asked
}

#[test]
fn the_thread_copies_a_long_log_into_the_file() {
    settings::set_usual();
    let directory = TempDir::new().expect("a directory");
    let (file, writer) = open(&directory);
    let checkpoints = start(&file);
    let megabytes = "INSERT INTO t VALUES (zeroblob(5000000))";
    writer.work().run_once(megabytes).expect("a row");
    let size = || fs::metadata(file.path()).expect("a file").len();
    assert!(size() < 1_000_000);

    assert!(!checkpoints.committed(PAGES - 1));
    assert_eq!(asked(&checkpoints), 0);
    assert!(!checkpoints.committed(PAGES));
    assert_eq!(asked(&checkpoints), 1);
    let until = Instant::now() + PATIENCE;
    while size() < 5_000_000 {
        assert!(Instant::now() < until, "nobody copies the log");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(checkpoints.stop(PATIENCE));
}

#[test]
fn who_writes_much_waits_for_the_thread_when_the_log_is_long() {
    settings::set_usual();
    let directory = TempDir::new().expect("a directory");
    let (file, _writer) = open(&directory);
    let checkpoints = start(&file);
    let long = WAIT_BYTES / checkpoints.page_size;
    checkpoints.pages.store(long - 1, Ordering::Relaxed);
    checkpoints.wait();
    assert_eq!(asked(&checkpoints), 0);

    checkpoints.pages.store(long, Ordering::Relaxed);
    checkpoints.wait();
    let state = turn(&checkpoints.state);
    assert_eq!((state.asked, state.done), (1, 1));
    drop(state);

    assert!(checkpoints.stop(PATIENCE));
    checkpoints.wait();
    let state = turn(&checkpoints.state);
    assert_eq!((state.asked, state.done), (2, 1));
}

#[test]
fn who_writes_copies_a_very_long_log_now_and_then() {
    settings::set_usual();
    let directory = TempDir::new().expect("a directory");
    let (file, _writer) = open(&directory);
    let checkpoints = start(&file);
    let very_long = BY_WRITERS_BYTES / checkpoints.page_size;
    assert!(!checkpoints.committed(very_long - 1));
    let before = asked(&checkpoints);
    assert!(checkpoints.committed(very_long));
    assert!(!checkpoints.committed(very_long + PAGES - 1));
    assert!(checkpoints.committed(very_long + PAGES));
    assert_eq!(asked(&checkpoints), before);
    assert!(!checkpoints.committed(1));
    assert!(checkpoints.committed(very_long));
    assert!(checkpoints.stop(PATIENCE));
}

#[test]
fn the_end_does_not_wait_for_ever_for_the_thread() {
    settings::set_usual();
    let directory = TempDir::new().expect("a directory");
    let (file, _writer) = open(&directory);
    let checkpoints = start(&file);
    assert!(checkpoints.stop(PATIENCE));
    assert!(checkpoints.stop(Duration::ZERO), "it ended already");

    // as one that a write to the disk keeps
    let (end, may_end) = std::sync::mpsc::channel::<()>();
    let stuck = thread::spawn(move || {
        let _ = may_end.recv_timeout(PATIENCE);
    });
    *turn(&checkpoints.thread) = Some(stuck);
    let begun = Instant::now();
    assert!(!checkpoints.stop(Duration::from_millis(50)));
    assert!(begun.elapsed() < PATIENCE);
    drop(end);
}

#[test]
fn a_file_without_a_log_has_no_checkpoints() {
    settings::set_usual();
    settings::set_no_wal();
    let directory = TempDir::new().expect("a directory");
    let (file, _writer) = open(&directory);
    assert!(Checkpoints::start(&file).expect("an answer").is_none());
}
