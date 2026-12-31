// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{settings, told::listener::WARNINGS};
use std::{sync::mpsc, thread};
use tempfile::TempDir;

const LONG: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(50);

fn number(work: &Work<'_>) -> Result<i64, Failure> {
    let mut number = 0;
    work.each("SELECT count(*) FROM t", [], |row| {
        number = row.get_unwrap(0);
        true
    })?;
    Ok(number)
}

fn open() -> (TempDir, Database) {
    settings::set_usual();
    let directory = TempDir::new().unwrap();
    let database = Database::new(directory.path().join("some.db"));
    let table = |work: &Work<'_>| work.run("CREATE TABLE t (a)", []);
    assert_eq!(database.open(1, table), Ok(()));
    (directory, database)
}

#[test]
fn few_connections_wait_for_the_next_one() {
    let (_directory, database) = open();
    let idle = || turn(&database.readers.connections).idle.len();
    let read = |more: &dyn Fn()| {
        let read = |work: &Work<'_>| {
            more();
            number(work)
        };
        assert_eq!(database.read(read), Ok(0));
    };
    read(&|| assert_eq!(idle(), 0));
    assert_eq!(idle(), 1);
    read(&|| assert_eq!(idle(), 0));
    assert_eq!(idle(), 1);
    read(&|| read(&|| read(&|| read(&|| {}))));
    assert_eq!(idle(), MOST_IDLE);
}

#[test]
fn a_reader_sees_what_is_committed_while_another_thread_writes() {
    let (_directory, database) = open();
    let result = database.write(|writer| {
        writer.write(|work| {
            work.run("INSERT INTO t VALUES (1)", [])?;
            assert_eq!(database.read(number), Ok(0));
            assert!(database.cache().is_none());
            Ok(())
        })
    });
    assert_eq!((result, database.read(number)), (Ok(()), Ok(1)));
}

#[test]
fn who_writes_has_the_turn_until_the_end() {
    let (_directory, database) = open();
    let (tell, has_turn) = mpsc::channel();
    thread::scope(|scope| {
        let result = database.write(|writer| {
            scope.spawn(|| {
                let turn = database.turn(Haste::Urgent).unwrap();
                tell.send(()).unwrap();
                drop(turn);
            });
            assert!(has_turn.recv_timeout(SHORT).is_err());
            writer.write(|work| work.run("INSERT INTO t VALUES (1)", []))
        });
        assert_eq!(result, Ok(()));
        assert_eq!(has_turn.recv_timeout(LONG), Ok(()));
    });
}

#[test]
fn the_end_waits_for_the_readers() {
    let (directory, database) = open();
    let (begun, has_begun) = mpsc::channel();
    thread::scope(|scope| {
        let database = &database;
        scope.spawn(move || {
            let result = database.read(|work| {
                begun.send(()).unwrap();
                sleep(SHORT);
                number(work)
            });
            assert_eq!(result, Ok(0));
        });
        has_begun.recv().unwrap();
        assert_eq!(database.close(LONG, LONG), Closing::Done);
    });
    assert_eq!(WARNINGS.take(), [""; 0]);
    assert_eq!(database.read(number), Err(Failure::Closed));
    // the WAL went into the file, which only the last connection does
    assert!(!directory.path().join("some.db-wal").exists());
}

#[test]
fn the_end_has_a_time_limit() {
    let (_directory, database) = open();
    let result = database.read(|work| {
        assert_eq!(database.close(SHORT, LONG), Closing::InUse);
        number(work)
    });
    // who reads can go on
    assert_eq!(result, Ok(0));
    assert!(WARNINGS.take()[0].contains("still in use"));
    assert_eq!(turn(&database.readers.connections).idle.len(), 0);
}

#[test]
fn a_slow_disk_does_not_keep_the_end() {
    let (directory, database) = open();
    let insert = |work: &mut Writer| work.work().run("INSERT INTO t VALUES (1)", []);
    assert_eq!(database.write(insert), Ok(()));
    assert_eq!(database.close(LONG, Duration::ZERO), Closing::NoTime);
    assert!(WARNINGS.take()[0].contains("no time to close it"));
    assert_eq!(database.write(insert), Err(Failure::Closed));
    // its log stays for the next start, which loses nothing
    assert!(directory.path().join("some.db-wal").exists());
    let file = rusqlite::Connection::open(directory.path().join("some.db")).unwrap();
    let count = file.query_row("SELECT count(*) FROM t", [], |row| row.get::<_, i64>(0));
    assert_eq!(count, Ok(1));

    let (begin, begins) = mpsc::channel();
    assert!(!is_done_within(Duration::ZERO, move || begin
        .send(())
        .unwrap()));
    assert_eq!(begins.recv_timeout(SHORT), Err(RecvTimeoutError::Timeout));

    let (go_on, goes_on) = mpsc::channel::<()>();
    let start = Instant::now();
    assert!(!is_done_within(SHORT, move || {
        let _ = goes_on.recv();
    }));
    assert!(start.elapsed() < LONG);
    drop(go_on);
    assert!(is_done_within(LONG, || sleep(SHORT)));
}

#[test]
fn the_end_waits_for_a_transaction_in_parts() {
    let (directory, database) = open();
    let run = |sql| database.in_turn(|writer| writer.work().run(sql, []));
    assert_eq!(run("BEGIN"), Ok(()));
    assert_eq!(run("INSERT INTO t VALUES (1)"), Ok(()));
    assert_eq!(database.close(SHORT, LONG), Closing::InUse);
    assert!(WARNINGS.take()[0].contains("still in use"));
    // it stays open, and its rows are not lost
    assert_eq!(run("COMMIT"), Ok(()));
    assert_eq!(database.close(SHORT, LONG), Closing::Done);
    assert_eq!(WARNINGS.take(), [""; 0]);
    assert_eq!(run("SELECT 1"), Err(Failure::Closed));
    let file = rusqlite::Connection::open(directory.path().join("some.db")).unwrap();
    let count = file.query_row("SELECT count(*) FROM t", [], |row| row.get::<_, i64>(0));
    assert_eq!(count, Ok(1));
}
