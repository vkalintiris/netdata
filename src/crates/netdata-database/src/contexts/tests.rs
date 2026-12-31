// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    settings,
    told::listener::{ERRORS, WARNINGS},
};
use rusqlite::Connection;
use std::{
    cell::RefCell,
    fs,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};
use tempfile::TempDir;

const HOST: [u8; 16] = [7; 16];

fn directory() -> TempDir {
    settings::set_usual();
    TempDir::new().unwrap()
}

fn open(directory: &TempDir) -> Contexts {
    Contexts::open(Some(directory.path()))
}

fn new() -> (TempDir, Contexts) {
    let directory = directory();
    let contexts = open(&directory);
    (directory, contexts)
}

/// Each of its numbers is another one.
fn context(id: &str) -> Context<&[u8]> {
    Context {
        id: Some(id.as_bytes()),
        version: 1_800_000_001,
        title: Some(b"a title"),
        chart_type: Some(b"stacked"),
        units: Some(b"KiB/s"),
        family: Some(b"a family"),
        priority: 1002,
        first_s: 1_800_000_003,
        last_s: 1_800_000_004,
        is_deleted: false,
    }
}

fn of(contexts: &Contexts, host: [u8; 16]) -> Vec<Context<Bytes>> {
    let mut found = Vec::new();
    let result = contexts.of_host(&host, |context| {
        found.push(context.map(|text| Bytes::from(*text)));
        true
    });
    assert_eq!(result, Ok(true));
    found
}

fn ids(contexts: &Contexts) -> Vec<String> {
    let found = of(contexts, HOST).into_iter();
    found
        .map(|context| String::from_utf8(context.id.unwrap().into()).unwrap())
        .collect()
}

/// Returns which contexts were deleted, in their order.
fn flush(contexts: &Contexts) -> Vec<String> {
    let mut deleted = Vec::new();
    contexts.flush(|host, id| {
        assert_eq!(*host, HOST);
        deleted.push(String::from_utf8(id.into()).unwrap());
    });
    deleted
}

#[test]
fn a_context_comes_back_as_it_was() {
    let directory = directory();
    let contexts = open(&directory);
    let odd = Context {
        // no UTF-8, and a zero in the middle
        id: Some(b"\xff\0b".as_slice()),
        title: Some(b""),
        family: None,
        version: u64::MAX,
        is_deleted: true,
        ..context("")
    };
    let all = [context("a"), odd.clone()];
    for context in &all {
        contexts.queue_store(&HOST, context);
    }
    contexts.queue_store(&[8; 16], &context("other"));
    assert_eq!(ids(&contexts), [""; 0]);
    assert_eq!(flush(&contexts), [""; 0]);
    let check = |contexts: &Contexts| {
        let all = all
            .each_ref()
            .map(|context| context.map(|text| Bytes::from(*text)));
        assert_eq!(of(contexts, HOST), all);
        assert_eq!(of(contexts, [8; 16]).len(), 1);
        assert_eq!(of(contexts, [9; 16]).len(), 0);
    };
    check(&contexts);
    contexts.close(Duration::MAX);
    let contexts = open(&directory);
    check(&contexts);
    // the bytes find the row again
    contexts.queue_delete(&HOST, odd.id.unwrap());
    contexts.flush(|_, _| {});
    assert_eq!(ids(&contexts), ["a"]);
    assert_eq!(ERRORS.take(), [""; 0]);
}

#[test]
fn the_newest_change_counts() {
    let (directory, contexts) = new();
    let store = |id, version| {
        let context = Context {
            version,
            ..context(id)
        };
        contexts.queue_store(&HOST, &context);
    };
    // in the order in which they were written, as an older Agent sees them
    let stored = || {
        let file = Connection::open(directory.path().join("context-meta.db")).unwrap();
        let mut rows = file
            .prepare("SELECT id || version FROM context WHERE typeof(id) = 'text' ORDER BY rowid")
            .unwrap();
        let rows = rows.query_map([], |row| row.get(0)).unwrap();
        rows.collect::<Result<Vec<String>, _>>().unwrap()
    };
    store("a", 1);
    store("b", 2);
    store("a", 3);
    assert_eq!(flush(&contexts), [""; 0]);
    assert_eq!(stored(), ["b2", "a3"]);
    // both ways round, and only the ones that were deleted are told, in the order of their last change
    contexts.queue_delete(&HOST, b"b");
    store("a", 4);
    store("b", 5);
    contexts.queue_delete(&HOST, b"a");
    assert_eq!(flush(&contexts), ["b", "a"]);
    assert_eq!(stored(), ["b5"]);
    // the next time nothing is left of it
    store("b", 6);
    assert_eq!(flush(&contexts), [""; 0]);
    assert_eq!(stored(), ["b6"]);
}

#[test]
fn a_context_that_is_deleted_is_told_before_its_row_goes() {
    let (_directory, contexts) = new();
    contexts.queue_store(&HOST, &context("a"));
    contexts.flush(|_, _| {});
    contexts.queue_delete(&HOST, b"a");
    let seen = RefCell::default();
    contexts.flush(|_, _| *seen.borrow_mut() = ids(&contexts));
    assert_eq!((seen.take(), ids(&contexts).len()), (vec!["a".into()], 0));
}

#[test]
fn what_changes_in_a_flush_waits_for_the_next() {
    let (_directory, contexts) = new();
    contexts.queue_delete(&HOST, b"a");
    contexts.flush(|_, _| contexts.queue_store(&HOST, &context("a")));
    assert_eq!(ids(&contexts).len(), 0);
    assert_eq!(flush(&contexts), [""; 0]);
    assert_eq!(ids(&contexts), ["a"]);
}

#[test]
fn a_row_that_fails_does_not_stop_the_others() {
    let (_directory, contexts) = new();
    let bad = Context {
        title: None,
        ..context("bad")
    };
    contexts.queue_store(&HOST, &bad);
    contexts.queue_store(&HOST, &context("good"));
    flush(&contexts);
    assert_eq!(ids(&contexts), ["good"]);
    let errors = ERRORS.take();
    assert!(errors[0].contains("NOT NULL constraint failed: context.title"));
}

#[test]
fn the_last_flush_ends_it() {
    let (_directory, contexts) = new();
    contexts.queue_store(&HOST, &context("a"));
    contexts.queue_delete(&HOST, b"b");
    let mut deleted = 0;
    contexts.flush_last(|_, _| deleted += 1);
    assert_eq!((ids(&contexts), deleted), (vec!["a".into()], 1));
    assert_eq!(WARNINGS.take(), [""; 0]);
    contexts.queue_store(&HOST, &context("late"));
    contexts.queue_delete(&HOST, b"a");
    flush(&contexts);
    assert_eq!(ids(&contexts), ["a"]);
    // one line for all of them
    let warnings = WARNINGS.take();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("after the last flush"));
}

#[test]
fn the_last_flush_does_not_copy_the_log() {
    let (directory, contexts) = new();
    let size = |name: &str| fs::metadata(directory.path().join(name)).unwrap().len();
    let before = size("context-meta.db");
    // each is a transaction, so the log has more pages than SQLite lets it have by itself
    for number in 0..2000 {
        contexts.queue_store(&HOST, &context(&format!("context {number}")));
    }
    contexts.flush_last(|_, _| {});
    assert_eq!(ids(&contexts).len(), 2000);
    assert_eq!(size("context-meta.db"), before);
    assert!(size("context-meta.db-wal") > 2000 * 4096);
}

#[test]
fn the_last_flush_has_a_time_limit() {
    let (_directory, contexts) = new();
    for id in ["a", "b", "c"] {
        contexts.queue_store(&HOST, &context(id));
    }
    contexts.write(Some(Instant::now()), |_, _| {});
    assert_eq!(ids(&contexts).len(), 0);
    assert!(WARNINGS.take()[0].contains("no time to store 3 changes"));
}

#[test]
fn the_last_flush_does_not_wait_forever_for_another() {
    let (_directory, contexts) = new();
    let (begun, has_begun) = mpsc::channel();
    let (end, may_end) = mpsc::channel();
    thread::scope(|scope| {
        let other = &contexts;
        other.queue_delete(&HOST, b"a");
        scope.spawn(move || {
            other.flush(|_, _| {
                // as while the disk keeps its commit
                let stuck = other.database.write(|_| {
                    begun.send(()).unwrap();
                    let _ = may_end.recv_timeout(PATIENCE_FOR_ANOTHER * 3);
                    Ok(())
                });
                assert_eq!(stuck, Ok(()));
            });
        });
        has_begun.recv().unwrap();
        contexts.queue_store(&HOST, &context("b"));
        let start = Instant::now();
        contexts.flush_last(|_, _| {});
        let took = start.elapsed();
        end.send(()).unwrap();
        assert!(took >= PATIENCE_FOR_ANOTHER && took < PATIENCE_FOR_ANOTHER * 2);
    });
    assert_eq!(ids(&contexts).len(), 0);
    assert!(WARNINGS.take()[0].contains("no time to store 1 changes"));
}

#[test]
fn many_threads_load_while_one_writes() {
    let (_directory, contexts) = new();
    for id in ["a", "b", "c"] {
        contexts.queue_store(&HOST, &context(id));
    }
    flush(&contexts);
    contexts.queue_delete(&HOST, b"d");
    let begun = AtomicUsize::new(0);
    // each has its row while the others have theirs, and the flush has its turn
    let wait_for_all = || {
        begun.fetch_add(1, Ordering::Relaxed);
        let start = Instant::now();
        while begun.load(Ordering::Relaxed) < 5 {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::yield_now();
        }
    };
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                settings::set_usual();
                let mut found = 0;
                let result = contexts.of_host(&HOST, |_| {
                    if found == 0 {
                        wait_for_all();
                    }
                    found += 1;
                    true
                });
                assert_eq!((result, found), (Ok(true), 3));
            });
        }
        contexts.flush(|_, _| wait_for_all());
    });
    contexts.close(Duration::MAX);
    assert_eq!(WARNINGS.take(), [""; 0]);
}

#[test]
fn who_loads_can_stop() {
    let (_directory, contexts) = new();
    for id in ["a", "b"] {
        contexts.queue_store(&HOST, &context(id));
    }
    flush(&contexts);
    let mut seen = 0;
    let result = contexts.of_host(&HOST, |_| {
        seen += 1;
        false
    });
    assert_eq!((result, seen), (Ok(false), 1));
}

#[test]
fn it_works_without_a_wal_and_without_a_file() {
    settings::set_no_wal();
    let directory = TempDir::new().unwrap();
    for contexts in [open(&directory), Contexts::open(None)] {
        contexts.queue_store(&HOST, &context("a"));
        flush(&contexts);
        assert_eq!(ids(&contexts), ["a"]);
    }
    assert_eq!(ERRORS.take(), [""; 0]);
}

#[test]
fn what_older_agents_left_goes_away() {
    let directory = directory();
    let path = directory.path().join("context-meta.db");
    open(&directory).close(Duration::MAX);
    let old = Connection::open(&path).unwrap();
    old.execute_batch(
        "PRAGMA user_version=0;
         CREATE TABLE context_metadata_cleanup (id INTEGER PRIMARY KEY, host_id BLOB, context TEXT NOT NULL);
         CREATE TRIGGER del_context1 AFTER DELETE ON context
             BEGIN INSERT INTO context_metadata_cleanup (host_id, context) VALUES (old.host_id, old.id); END;
         CREATE TABLE filler (a);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
             INSERT INTO filler SELECT randomblob(100) FROM n;
         DROP TABLE filler;",
    )
    .unwrap();
    drop(old);
    let before = fs::metadata(&path).unwrap().len();
    let contexts = open(&directory);
    contexts.close(Duration::MAX);
    assert!(fs::metadata(&path).unwrap().len() < before / 5);
    let now = Connection::open(&path).unwrap();
    let number = |sql| now.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(number("PRAGMA user_version"), 1);
    let old = "SELECT count(*) FROM sqlite_schema WHERE name IN ('del_context1', 'context_metadata_cleanup')";
    assert_eq!(number(old), 0);
}

#[test]
fn a_file_of_another_program_can_be_read() {
    let directory = directory();
    let contexts = open(&directory);
    contexts.queue_store(&HOST, &context("a"));
    flush(&contexts);
    contexts.close(Duration::MAX);
    let other = Connection::open(directory.path().join("context-meta.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    // it cannot be set up, for which each statement waits a second
    let contexts = open(&directory);
    assert!(ERRORS.take()[0].contains("database is locked"));
    assert_eq!(ids(&contexts), ["a"]);
    other.execute_batch("ROLLBACK").unwrap();
    contexts.queue_store(&HOST, &context("b"));
    flush(&contexts);
    assert_eq!(ids(&contexts), ["a", "b"]);
}

#[test]
fn a_damaged_file_does_not_stop_the_agent() {
    let directory = directory();
    fs::write(directory.path().join("context-meta.db"), [b'x'; 8192]).unwrap();
    let contexts = open(&directory);
    contexts.queue_store(&HOST, &context("a"));
    flush(&contexts);
    let result = contexts.of_host(&HOST, |_| true);
    assert_eq!(result, Err(Failure::NotADatabase));
    assert!(ERRORS.take()[0].contains("not a database"));
}

#[test]
fn values_of_other_types_are_read_as_c_reads_them() {
    let directory = directory();
    let contexts = open(&directory);
    let other = Connection::open(directory.path().join("context-meta.db")).unwrap();
    let insert = "INSERT INTO context VALUES (x'07070707070707070707070707070707', 'a', '12x', 3, 1.5, x'41', -1, 2.9, x'39', 'no', NULL)";
    other.execute(insert, []).unwrap();
    let text = |text: &str| Some(Bytes::from(text.as_bytes()));
    let expected = Context {
        id: text("a"),
        version: 12,
        title: text("3"),
        chart_type: text("1.5"),
        units: text("A"),
        family: None,
        priority: u64::MAX,
        first_s: 2,
        last_s: 9,
        is_deleted: false,
    };
    assert_eq!(of(&contexts, HOST), [expected]);
}

#[test]
fn the_figures_of_the_cache() {
    let (_directory, contexts) = new();
    contexts.queue_store(&HOST, &context("a"));
    flush(&contexts);
    let cache = contexts.cache().unwrap();
    assert!(cache.hits > 0 && cache.writes > 0);
    contexts.close(Duration::MAX);
    assert!(contexts.cache().is_none());
}
