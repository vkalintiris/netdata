// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{loose, settings, told::listener::ERRORS, turns::Haste};
use rusqlite::Connection;
use std::{sync::mpsc::channel, thread, time::Instant};
use tempfile::TempDir;

const SHORT: Duration = Duration::from_millis(50);

struct Test {
    meta: Meta,
    turns: &'static Turns,
    /// The connection of C.
    of_c: Connection,
    directory: TempDir,
}

fn open(journal: &str) -> Test {
    settings::set_usual();
    if journal == "DELETE" {
        settings::set_no_wal();
    }
    let directory = TempDir::new().unwrap();
    let turns = Box::leak(Box::<Turns>::default());
    let meta = Meta::open(Some(directory.path()), turns).unwrap();
    let of_c = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    of_c.execute_batch("CREATE TABLE t (a)").unwrap();
    Test {
        meta,
        turns,
        of_c,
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
fn c_and_rust_see_what_the_other_one_writes() {
    let test = open("WAL");
    test.of_c.execute("INSERT INTO t VALUES (1)", []).unwrap();
    assert_eq!(test.meta.read(count), Ok(1));
    assert_eq!(store(&test.meta), Ok(()));
    let seen = |sql| test.of_c.query_row(sql, [], |row| row.get::<_, i64>(0));
    assert_eq!(seen("SELECT count(*) FROM t"), Ok(2));
}

#[test]
fn a_write_waits_for_its_turn_and_a_read_does_not() {
    let test = open("WAL");
    test.turns.take(Haste::Patient);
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
        assert!(test.turns.is_wanted());
        test.turns.give_back();
        assert_eq!(done.recv(), Ok(Ok(1)));
    });
}

#[test]
fn who_has_the_turn_already_does_not_wait_for_itself() {
    let test = open("WAL");
    test.turns.take(Haste::Urgent);
    assert_eq!(store(&test.meta), Err(Failure::Failed));
    assert!(ERRORS.take()[0].contains("this thread writes already"));
    test.turns.give_back();
    assert_eq!(store(&test.meta), Ok(()));
}

#[test]
fn a_file_without_a_log_can_be_read_too() {
    let test = open("DELETE");
    assert_eq!(store(&test.meta), Ok(()));
    assert_eq!(test.meta.read(count), Ok(1));
    assert_eq!(test.meta.read_beside(count), Ok(1));
    assert!(!test.meta.start_checkpoints());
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

    assert!(test.meta.start_checkpoints());
    fill();
    let until = Instant::now() + PATIENCE;
    while size() < 10_000_000 {
        assert!(Instant::now() < until, "the thread does not copy the log");
        thread::sleep(Duration::from_millis(5));
    }
    test.meta.stop_checkpoints();
    assert!(test.meta.checkpoints().is_none());
    fill();
    assert!(size() > 15_000_000);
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
    test.meta.close();
    assert_eq!(store(&test.meta), Err(Failure::Closed));
    assert_eq!(test.meta.read(count), Err(Failure::Closed));
    assert!(test.meta.cache().is_none());
    assert_eq!(ERRORS.take(), [""; 0]);
    // C still uses it
    assert_eq!(test.of_c.execute("INSERT INTO t VALUES (1)", []), Ok(1));
}

/// The only test that uses that of the Agent.
#[test]
fn the_one_of_the_agent_for_tests_is_in_memory() {
    settings::set_usual();
    assert!(matches!(of_agent(), Err(Failure::Closed)));
    open_of_agent(None).unwrap();
    let of_c = Connection::open(FOR_TESTS).unwrap();
    of_c.execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (5), (6)")
        .unwrap();
    assert!(probe::change("INSERT INTO t VALUES (?), (x'01')", &[&7]));
    assert_eq!(
        probe::numbers("SELECT a, 1 FROM t LIMIT 3", &[]),
        [[5, 1], [6, 1], [7, 1]]
    );
    assert_eq!(probe::bytes("SELECT a FROM t WHERE a > 'a'"), [[1]]);
    of_agent().unwrap().close();
    assert_eq!(
        of_c.query_row("SELECT count(*) FROM t", [], |row| row.get(0)),
        Ok(4)
    );
}
