// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{loose, settings, told::listener::ERRORS};
use rusqlite::Connection;
use std::{sync::mpsc::channel, thread, time::Instant};
use tempfile::TempDir;

const SHORT: Duration = Duration::from_millis(50);

struct Test {
    meta: Meta,
    /// Another program, which reads and writes the file.
    other: Connection,
    directory: TempDir,
}

fn open(journal: &str) -> Test {
    settings::set_usual();
    if journal == "DELETE" {
        settings::set_no_wal();
    }
    let directory = TempDir::new().unwrap();
    let meta = Meta::open(Some(directory.path())).unwrap();
    let other = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    other.execute_batch("CREATE TABLE t (a)").unwrap();
    Test {
        meta,
        other,
        directory,
    }
}

fn count(work: &Work<'_>) -> Result<i64, Failure> {
    let mut count = 0;
    work.each("SELECT count(*) FROM t", [], |row| {
        count = loose::integer(row, 0);
        true
    })?;
    Ok(count)
}

fn store(meta: &Meta) -> Result<(), Failure> {
    meta.write(|work| work.run("INSERT INTO t VALUES (1)", []))
}

#[test]
fn each_program_sees_what_the_other_one_writes() {
    let test = open("WAL");
    test.other.execute("INSERT INTO t VALUES (1)", []).unwrap();
    assert_eq!(test.meta.read(count), Ok(1));
    assert_eq!(store(&test.meta), Ok(()));
    let seen = |sql| test.other.query_row(sql, [], |row| row.get::<_, i64>(0));
    assert_eq!(seen("SELECT count(*) FROM t"), Ok(2));
}

#[test]
fn a_write_waits_for_its_turn_and_a_read_does_not() {
    let test = open("WAL");
    let turn = test.meta.patient_turn().unwrap();
    thread::scope(|scope| {
        let (tell, done) = channel();
        let meta = &test.meta;
        scope.spawn(move || {
            tell.send(meta.read(count)).unwrap();
            store(meta).unwrap();
            tell.send(meta.read(count)).unwrap();
        });
        assert_eq!(done.recv(), Ok(Ok(0)));
        assert!(done.recv_timeout(SHORT).is_err());
        assert!(test.meta.turn_is_wanted());
        drop(turn);
        assert_eq!(done.recv(), Ok(Ok(1)));
    });
}

#[test]
fn who_has_the_turn_already_does_not_wait_for_itself() {
    let test = open("WAL");
    let turn = test.meta.patient_turn().unwrap();
    assert_eq!(store(&test.meta), Err(Failure::Failed));
    assert!(ERRORS.take()[0].contains("this thread writes already"));
    drop(turn);
    assert_eq!(store(&test.meta), Ok(()));
}

#[test]
fn a_file_without_a_log_can_be_read_too() {
    let test = open("DELETE");
    assert_eq!(store(&test.meta), Ok(()));
    assert_eq!(test.meta.read(count), Ok(1));
    assert_eq!(test.meta.read_beside(count), Ok(1));
    test.meta.start_checkpoints();
    assert!(test.meta.checkpoints().is_none());
}

#[test]
fn sqlite_copies_a_long_log_when_no_thread_does() {
    let test = open("WAL");
    let file = test.directory.path().join("netdata-meta.db");
    let size = || fs::metadata(&file).unwrap().len();
    let fill = || {
        let megabytes = "INSERT INTO t VALUES (zeroblob(5000000))";
        assert_eq!(test.meta.write(|work| work.run(megabytes, [])), Ok(()));
    };
    fill();
    assert!(size() > 5_000_000);

    test.meta.start_checkpoints();
    fill();
    let until = Instant::now() + PATIENCE;
    while size() < 10_000_000 {
        assert!(Instant::now() < until, "the thread does not copy the log");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(test.meta.stop_checkpoints());
    assert!(test.meta.checkpoints().is_none());
    fill();
    assert!(size() > 15_000_000);
}

#[test]
fn nobody_copies_a_log_that_is_kept_until_the_file_is_closed() {
    let test = open("WAL");
    let file = test.directory.path().join("netdata-meta.db");
    let size = || fs::metadata(&file).unwrap().len();
    let megabytes = "INSERT INTO t VALUES (zeroblob(5000000))";
    let fill = || assert_eq!(test.meta.write(|work| work.run(megabytes, [])), Ok(()));
    test.meta.start_checkpoints();
    test.meta.keep_log();
    fill();
    // as long as this one no log is: who writes much does not wait for the thread, nor copies it
    test.meta.checkpoints().unwrap().committed(1_000_000);
    drop(test.meta.patient_turn().unwrap());
    fill();
    assert!(test.meta.stop_checkpoints());
    fill();
    assert!(size() < 1_000_000);

    test.other.close().unwrap();
    assert_eq!(test.meta.close(Duration::MAX), Closing::Done);
    assert!(size() > 15_000_000);
}

#[test]
fn the_log_is_kept_without_waiting_for_who_writes() {
    let test = open("WAL");
    test.meta.start_checkpoints();
    let (kept, is_kept) = channel();
    let turn = test.meta.patient_turn().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            test.meta.keep_log();
            kept.send(()).unwrap();
        });
        assert_eq!(is_kept.recv_timeout(PATIENCE), Ok(()));
        drop(turn);
    });
    assert!(test.meta.stop_checkpoints());
}

#[test]
fn a_damaged_file_is_marked_by_who_writes_too() {
    let test = open("WAL");
    let failure = test.meta.write(|_| Err::<(), _>(Failure::Damaged));
    assert_eq!(failure, Err(Failure::Damaged));
    assert!(
        test.directory
            .path()
            .join(".netdata-meta.db.recover")
            .exists()
    );
    assert_eq!(ERRORS.take().len(), 1);
}

#[test]
fn nothing_is_stored_after_the_end() {
    let test = open("WAL");
    assert_eq!(test.meta.close(Duration::MAX), Closing::Done);
    assert_eq!(store(&test.meta), Err(Failure::Closed));
    assert_eq!(test.meta.read(count), Err(Failure::Closed));
    assert!(test.meta.cache().is_none());
    assert_eq!(ERRORS.take(), [""; 0]);
    // the other one still uses it
    assert_eq!(test.other.execute("INSERT INTO t VALUES (1)", []), Ok(1));
}

#[test]
fn the_end_leaves_one_file_and_counts_for_the_next_start() {
    let test = open("WAL");
    let path = test.directory.path().join("netdata-meta.db");
    let sql = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)
               INSERT INTO t SELECT i FROM n";
    let index = "CREATE INDEX i ON t (a)";
    let fill = |work: &Work<'_>| work.run(index, []).and_then(|()| work.run(sql, []));
    assert_eq!(test.meta.write(fill), Ok(()));
    let one = |work: &Work<'_>| work.run("DELETE FROM t WHERE a = 1", []);
    assert_eq!(test.meta.write(one), Ok(()));
    test.other.close().unwrap();
    assert_eq!(test.meta.close(Duration::MAX), Closing::Done);
    assert!(!path.with_file_name("netdata-meta.db-wal").exists());
    let file = Connection::open(path).unwrap();
    let counted = "SELECT count(*) FROM sqlite_stat1 WHERE tbl = 't'";
    let counted = file.query_row(counted, [], |row| row.get::<_, i64>(0));
    assert_eq!(counted, Ok(1));
}

#[test]
fn the_one_of_the_agent_for_tests_is_in_memory() {
    let _alone = without_that_of_the_agent();
    settings::set_usual();
    assert!(matches!(of_agent(), Err(Failure::Closed)));
    open_of_agent(None).unwrap();
    let other = Connection::open(FOR_TESTS).unwrap();
    other
        .execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (5), (6)")
        .unwrap();
    assert!(probe::change("INSERT INTO t VALUES (?), (x'01')", &[&7]));
    assert_eq!(
        probe::numbers("SELECT a, 1 FROM t LIMIT 3", &[]),
        [[5, 1], [6, 1], [7, 1]]
    );
    assert_eq!(probe::bytes("SELECT a FROM t WHERE a > 'a'"), [[1]]);
    assert_eq!(of_agent().unwrap().close(Duration::MAX), Closing::Done);
    assert_eq!(
        other.query_row("SELECT count(*) FROM t", [], |row| row.get(0)),
        Ok(4)
    );
}
