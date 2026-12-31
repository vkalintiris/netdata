// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    settings,
    told::listener::{ERRORS, TIME_OF_DAY_S, WARNINGS},
};
use rusqlite::Connection;
use std::{
    sync::mpsc::{Receiver, channel},
    thread,
    time::Duration,
};
use tempfile::TempDir;

const HOST: [u8; 16] = [7; 16];
const SHORT: Duration = Duration::from_millis(50);

struct Test {
    meta: Arc<Meta>,
    /// Another program, which reads and writes the file.
    other: Connection,
    directory: TempDir,
}

fn open() -> Test {
    settings::set_usual();
    open_as_set()
}

fn open_as_set() -> Test {
    let directory = TempDir::new().unwrap();
    let meta = Arc::new(Meta::open(Some(directory.path())).unwrap());
    let other = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    // for who holds the file here, and no wait for the scan
    other.busy_timeout(Duration::ZERO).unwrap();
    Test {
        meta,
        other,
        directory,
    }
}

impl Test {
    fn scan(&self) -> Scan {
        self.meta.scan(&HOST).unwrap()
    }

    /// As SQLite writes the values in a statement, so NULL, a text and a number are told apart. One row is a line.
    fn rows(&self, table: &str, columns: &str) -> Vec<String> {
        let quoted: Vec<_> = columns
            .split(' ')
            .map(|name| format!("quote({name})"))
            .collect();
        let quoted = quoted.join(" || ' ' || ");
        let sql = format!("SELECT {quoted} FROM {table} ORDER BY rowid");
        let mut statement = self.other.prepare(&sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    fn charts(&self) -> Vec<String> {
        self.rows("chart", "id")
    }

    fn dimensions(&self) -> Vec<String> {
        self.rows("dimension", "id")
    }

    /// Another thread writes a row, as soon as it can.
    fn write_beside(&self) -> Receiver<Result<(), Failure>> {
        let (tell, done) = channel();
        let meta = Arc::clone(&self.meta);
        thread::spawn(move || {
            let host = "INSERT INTO host (host_id, hostname) VALUES (randomblob(16), 'beside')";
            tell.send(meta.write(|work| work.run(host, []))).unwrap();
        });
        done
    }

    fn wait_until_wanted(&self) {
        while !self.meta.turn_is_wanted() {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn chart(id: &str) -> Chart<'_> {
    Chart {
        uuid: uuid_of(id),
        kind: b"test",
        id: id.as_bytes(),
        name: b"",
        family: b"",
        context: b"",
        title: b"",
        units: b"",
        plugin: b"",
        module: b"",
        priority: 0,
        update_every: 1,
        chart_type: 0,
        memory_mode: 0,
        entries: 0,
    }
}

fn dimension(id: &str) -> Dimension<'_> {
    Dimension {
        uuid: uuid_of(id),
        chart: uuid_of("a"),
        id: id.as_bytes(),
        name: id.as_bytes(),
        multiplier: 1,
        divisor: 1,
        algorithm: 0,
        is_hidden: false,
    }
}

fn uuid_of(id: &str) -> [u8; 16] {
    [id.as_bytes()[0]; 16]
}

fn labels<'a>(of: &'a [(&'a str, &'a str, i64)]) -> impl Iterator<Item = Label<'a>> {
    of.iter().map(|(key, value, source)| Label {
        key: key.as_bytes(),
        value: value.as_bytes(),
        source: *source,
    })
}

const CHART: &str = "chart_id host_id type id name family context title unit plugin module priority update_every chart_type memory_mode history_entries";

#[test]
fn a_chart_is_stored_and_gets_new_values() {
    let test = open();
    let first = Chart {
        uuid: [0xaa; 16],
        kind: b"disk",
        id: b"sda",
        name: b"root",
        family: b"family",
        context: b"disk.io",
        title: b"Title",
        units: b"KiB/s",
        plugin: b"plugin",
        module: b"module",
        priority: 2000,
        update_every: 2,
        chart_type: 3,
        memory_mode: 4,
        entries: 3600,
    };
    let empty = Chart {
        uuid: [0xbb; 16],
        ..chart("b")
    };
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&first), Ok(()));
    assert_eq!(scan.store_chart(&empty), Ok(()));
    assert!(scan.end());
    let uuid = |byte: &str| format!("X'{}'", byte.repeat(16));
    let host = uuid("07");
    let expected = [
        format!(
            "{} {host} 'disk' 'sda' 'root' 'family' 'disk.io' 'Title' 'KiB/s' 'plugin' 'module' 2000 2 3 4 3600",
            uuid("AA")
        ),
        // a chart without a name is one with NULL, all other texts are there
        format!(
            "{} {host} 'test' 'b' NULL '' '' '' '' '' '' 0 1 0 0 0",
            uuid("BB")
        ),
    ];
    assert_eq!(test.rows("chart", CHART), expected);

    let second = Chart {
        uuid: first.uuid,
        kind: b"k",
        id: b"i",
        name: b"",
        family: b"f",
        context: b"c",
        title: b"t",
        units: b"u",
        plugin: b"p",
        module: b"m",
        priority: -1,
        update_every: 5,
        chart_type: 6,
        memory_mode: 7,
        entries: 8,
    };
    // of another node: that does not happen, and it stays where it is
    let mut scan = test.meta.scan(&[8; 16]).unwrap();
    assert_eq!(scan.store_chart(&second), Ok(()));
    assert!(scan.end());
    let expected = [
        format!(
            "{} {host} 'k' 'i' NULL 'f' 'c' 't' 'u' 'p' 'm' -1 5 6 7 8",
            uuid("AA")
        ),
        expected[1].clone(),
    ];
    assert_eq!(test.rows("chart", CHART), expected);
}

#[test]
fn a_dimension_is_stored_and_gets_new_values() {
    let test = open();
    let columns = "rowid dim_id chart_id id name multiplier divisor algorithm options";
    let first = Dimension {
        uuid: [0xaa; 16],
        chart: [0xcc; 16],
        id: b"reads",
        name: b"Reads",
        multiplier: -8,
        divisor: 1024,
        algorithm: 2,
        is_hidden: true,
    };
    let other = Dimension {
        uuid: [0xbb; 16],
        name: b"",
        ..dimension("b")
    };
    let mut scan = test.scan();
    assert_eq!(scan.store_dimension(&first), Ok(()));
    assert_eq!(scan.store_dimension(&other), Ok(()));
    assert!(scan.end());
    let uuid = |byte: &str| format!("X'{}'", byte.repeat(16));
    let (a, b, chart) = (uuid("AA"), uuid("BB"), uuid("CC"));
    let other = format!("2 {b} {} 'b' '' 1 1 0 NULL", uuid("61"));
    let expected = [
        format!("1 {a} {chart} 'reads' 'Reads' -8 1024 2 'hidden'"),
        other.clone(),
    ];
    assert_eq!(test.rows("dimension", columns), expected);

    let second = Dimension {
        uuid: first.uuid,
        chart: [0xdd; 16],
        id: b"i",
        name: b"n",
        multiplier: 3,
        divisor: 4,
        algorithm: 5,
        is_hidden: false,
    };
    let mut scan = test.scan();
    assert_eq!(scan.store_dimension(&second), Ok(()));
    assert!(scan.end());
    // its number is the order in which users see it
    let expected = [format!("1 {a} {chart} 'i' 'n' 3 4 5 NULL"), other];
    assert_eq!(test.rows("dimension", columns), expected);
}

#[test]
fn labels_get_new_values_and_those_that_are_gone_stay() {
    let test = open();
    let mut scan = test.scan();
    TIME_OF_DAY_S.set(5);
    let first = [("key", "value", 1), ("gone", "", 2), ("same", "s", 1)];
    assert_eq!(scan.store_labels(&[0xaa; 16], labels(&first)), Ok(()));
    assert_eq!(
        scan.store_labels(&[0xbb; 16], labels(&[("key", "other", 1)])),
        Ok(())
    );
    TIME_OF_DAY_S.set(6);
    let second = [("key", "new", 4), ("same", "s", 1), ("more", "m", 1)];
    assert_eq!(scan.store_labels(&[0xaa; 16], labels(&second)), Ok(()));
    assert_eq!(scan.store_labels(&[0xaa; 16], labels(&[])), Ok(()));
    assert!(scan.end());
    let (a, b) = ("AA".repeat(16), "BB".repeat(16));
    let expected = [
        format!("X'{a}' 4 'key' 'new' 6"),
        format!("X'{a}' 2 'gone' '' 5"),
        format!("X'{a}' 1 'same' 's' 6"),
        format!("X'{b}' 1 'key' 'other' 5"),
        format!("X'{a}' 1 'more' 'm' 6"),
    ];
    let columns = "chart_id source_type label_key label_value date_created";
    assert_eq!(test.rows("chart_label", columns), expected);
}

#[test]
fn texts_are_bytes() {
    let test = open();
    let mut scan = test.scan();
    let title = Chart {
        title: b"caf\xe9",
        ..chart("a")
    };
    assert_eq!(scan.store_chart(&title), Ok(()));
    let label = Label {
        key: b"k\xe9",
        value: b"\xff",
        source: 1,
    };
    assert_eq!(
        scan.store_labels(&uuid_of("a"), [label].into_iter()),
        Ok(())
    );
    assert!(scan.end());
    let found = test.rows("chart", "typeof(title) hex(title)");
    assert_eq!(found, ["'text' '636166E9'"]);
    let found = test.rows(
        "chart_label",
        "typeof(label_key) hex(label_key) hex(label_value)",
    );
    assert_eq!(found, ["'text' '6BE9' 'FF'"]);
}

#[test]
fn all_rows_are_one_transaction_when_nobody_waits() {
    let test = open();
    let mut scan = test.scan();
    for id in ["a", "b"] {
        assert_eq!(scan.store_chart(&chart(id)), Ok(()));
        scan.let_others_write();
        assert_eq!(test.charts(), [""; 0]);
    }
    assert!(scan.end());
    assert_eq!(test.charts(), ["'a'", "'b'"]);
}

#[test]
fn who_waits_writes_between_two_rows() {
    let test = open();
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("a")), Ok(()));
    let done = test.write_beside();
    test.wait_until_wanted();
    assert!(done.recv_timeout(SHORT).is_err());
    scan.let_others_write();
    assert_eq!(done.recv(), Ok(Ok(())));
    assert_eq!(test.charts(), ["'a'"]);

    // the scan has the turn again, and what was written stays when the rest is lost
    assert_eq!(scan.store_chart(&chart("b")), Ok(()));
    let late = test.write_beside();
    assert!(late.recv_timeout(SHORT).is_err());
    drop(scan);
    assert_eq!(late.recv(), Ok(Ok(())));
    assert_eq!(test.rows("host", "hostname"), ["'beside'", "'beside'"]);
    assert_eq!(test.charts(), ["'a'"]);
}

#[test]
fn others_go_before_the_scan() {
    let test = open();
    let turn = test.meta.patient_turn().unwrap();
    let (tell, order) = channel();
    thread::scope(|scope| {
        let (test, first) = (&test, tell.clone());
        let meta = Arc::clone(&test.meta);
        scope.spawn(move || {
            let scan = meta.scan(&HOST).unwrap();
            first.send("scan").unwrap();
            assert!(scan.end());
        });
        thread::sleep(SHORT);
        let meta = Arc::clone(&test.meta);
        scope.spawn(move || {
            let write = |_: &Work<'_>| {
                tell.send("other").unwrap();
                Ok(())
            };
            meta.write(write).unwrap();
        });
        test.wait_until_wanted();
        drop(turn);
    });
    assert_eq!(order.iter().collect::<Vec<_>>(), ["other", "scan"]);
}

#[test]
fn a_row_that_is_refused_takes_no_other_with_it() {
    let test = open();
    let refuse = "CREATE TRIGGER no BEFORE INSERT ON chart WHEN NEW.id = 'bad' BEGIN SELECT RAISE(ABORT, 'refused'); END;
         CREATE TRIGGER no_label BEFORE INSERT ON chart_label WHEN NEW.label_key = 'bad' BEGIN SELECT RAISE(ABORT, 'refused'); END;
         CREATE TRIGGER no_dimension BEFORE INSERT ON dimension WHEN NEW.id = 'bad' BEGIN SELECT RAISE(ABORT, 'refused'); END";
    test.other.execute_batch(refuse).unwrap();
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("bad")), Err(Failure::Failed));
    assert_eq!(scan.store_chart(&chart("a")), Ok(()));
    let some = [("x", "", 1), ("bad", "", 1), ("y", "", 1)];
    assert_eq!(
        scan.store_labels(&uuid_of("a"), labels(&some)),
        Err(Failure::Failed)
    );
    assert_eq!(
        scan.store_dimension(&dimension("bad")),
        Err(Failure::Failed)
    );
    assert_eq!(scan.store_dimension(&dimension("c")), Ok(()));
    // all that was said to be stored is
    assert!(scan.end());
    assert_eq!(
        (test.charts(), test.dimensions()),
        (vec!["'a'".into()], vec!["'c'".into()])
    );
    assert!(ERRORS.take()[0].contains("refused"));
}

#[test]
fn the_end_says_when_a_row_took_the_others_with_it() {
    let test = open();
    let undo = "CREATE TRIGGER no BEFORE INSERT ON dimension WHEN NEW.id = 'bad' BEGIN SELECT RAISE(ROLLBACK, 'undone'); END";
    test.other.execute_batch(undo).unwrap();
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("a")), Ok(()));
    assert_eq!(
        scan.store_dimension(&dimension("bad")),
        Err(Failure::Failed)
    );
    // these are a transaction again, and not one each
    assert_eq!(scan.store_chart(&chart("b")), Ok(()));
    assert_eq!(scan.store_dimension(&dimension("c")), Ok(()));
    assert_eq!(test.charts(), [""; 0]);
    assert!(!scan.end());
    assert_eq!(
        (test.charts(), test.dimensions()),
        (vec!["'b'".into()], vec!["'c'".into()])
    );

    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("a")), Ok(()));
    assert!(scan.end());
}

#[test]
fn a_full_disk_takes_all_rows_back() {
    let test = open();
    let pages = "PRAGMA max_page_count = 1";
    let limited = test.meta.in_turn(|writer| writer.work().run_once(pages));
    assert_eq!(limited, Ok(()));
    let title = vec![b'x'; 100_000];
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("a")), Ok(()));
    let large = Chart {
        title: &title,
        ..chart("b")
    };
    assert_eq!(scan.store_chart(&large), Err(Failure::Failed));
    // SQLite takes back the other one too
    assert!(!scan.end());
    assert_eq!(test.charts(), [""; 0]);
    assert_eq!(test.write_beside().recv(), Ok(Ok(())));
}

/// Without a log, who reads keeps a COMMIT out. SQLite keeps the transaction then.
#[test]
fn the_end_says_when_the_file_cannot_be_written() {
    settings::set_usual();
    settings::set_no_wal();
    let test = open_as_set();
    let read = |sql| test.other.execute_batch(sql).unwrap();
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("a")), Ok(()));
    read("BEGIN; SELECT * FROM chart");
    assert!(!scan.end());
    read("COMMIT");
    assert_eq!(test.charts(), [""; 0]);
    // nothing is left open
    assert_eq!(test.write_beside().recv(), Ok(Ok(())));

    // the same in the middle, and all is well at the end
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("a")), Ok(()));
    let done = test.write_beside();
    test.wait_until_wanted();
    read("BEGIN; SELECT * FROM chart");
    let (tell, is_told) = channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            scan.let_others_write();
            tell.send(()).unwrap();
        });
        // the reader keeps the other one out too
        assert_eq!(done.recv(), Ok(Err(Failure::Failed)));
        is_told.recv().unwrap();
    });
    read("COMMIT");
    assert_eq!(scan.store_chart(&chart("b")), Ok(()));
    assert!(!scan.end());
    assert_eq!(test.charts(), ["'b'"]);
}

#[test]
fn the_next_row_tries_it_again_when_another_program_has_the_file() {
    let test = open();
    test.other.execute_batch("BEGIN IMMEDIATE").unwrap();
    // nothing to store, so nothing to wait for
    assert!(test.scan().end());
    let mut scan = test.scan();
    assert_eq!(scan.store_chart(&chart("a")), Err(Failure::Failed));
    assert!(ERRORS.take()[0].contains("locked"));
    test.other.execute_batch("COMMIT").unwrap();
    assert_eq!(scan.store_chart(&chart("b")), Ok(()));
    // the first one was not said to be stored
    assert!(scan.end());
    assert_eq!(test.charts(), ["'b'"]);
}

#[test]
fn a_thread_has_one_turn_at_a_time() {
    let test = open();
    let scan = test.scan();
    assert_eq!(test.meta.scan(&HOST).err(), Some(Failure::Failed));
    let write = |work: &Work<'_>| work.run("DELETE FROM chart", []);
    assert_eq!(test.meta.write(write), Err(Failure::Failed));
    assert!(scan.end());
    assert_eq!(ERRORS.take().len(), 2);
    assert_eq!(test.meta.write(write), Ok(()));
}

#[test]
fn a_scan_waits_for_the_copy_of_a_long_log() {
    let test = open();
    test.meta.start_checkpoints();
    assert_eq!(test.write_beside().recv(), Ok(Ok(())));
    let is_copied = || {
        let file = std::fs::read(test.directory.path().join("netdata-meta.db")).unwrap();
        file.windows(6).any(|bytes| bytes == b"beside")
    };
    assert!(!is_copied());
    // so long that its writers copy it: this does not ask the thread
    assert!(test.meta.checkpoints().unwrap().committed(1_000_000));
    let scan = test.scan();
    assert!(is_copied());
    assert!(scan.end());
    assert!(test.meta.stop_checkpoints());
}

#[test]
fn a_scan_at_the_end_commits_in_parts() {
    let test = open();
    let store = |scan: &mut Scan, first: u32| {
        for number in first..first + ROWS_AT_THE_END {
            scan.let_others_write();
            let mut one = dimension("d");
            one.uuid[..4].copy_from_slice(&number.to_le_bytes());
            assert_eq!(scan.store_dimension(&one), Ok(()));
        }
        scan.let_others_write();
    };
    let most = ROWS_AT_THE_END as usize;
    let mut scan = test.scan();
    store(&mut scan, 0);
    assert_eq!(test.dimensions().len(), 0);
    assert!(scan.end());
    assert_eq!(test.dimensions().len(), most);

    test.meta.keep_log();
    let mut scan = test.scan();
    store(&mut scan, ROWS_AT_THE_END);
    assert_eq!(test.dimensions().len(), 2 * most);
    let result = scan.store_dimension(&dimension("e"));
    assert_eq!(result, Ok(()));
    scan.let_others_write();
    assert_eq!(test.dimensions().len(), 2 * most);
    assert!(scan.end());
    assert_eq!(test.dimensions().len(), 2 * most + 1);
}

#[test]
fn a_damage_that_a_scan_finds_is_marked() {
    let test = open();
    let failure = test.meta.in_turn(|_| Err::<(), _>(Failure::Damaged));
    assert_eq!(failure, Err(Failure::Damaged));
    let mark = test.directory.path().join(".netdata-meta.db.recover");
    assert!(mark.exists());
    assert_eq!(ERRORS.take().len(), 1);
}

#[test]
fn nothing_is_stored_after_the_end_of_the_agent() {
    let test = open();
    let mut scan = test.scan();
    test.meta.close(Duration::MAX);
    assert_eq!(scan.store_chart(&chart("a")), Err(Failure::Closed));
    assert!(!scan.end());
    assert_eq!(test.meta.scan(&HOST).err(), Some(Failure::Closed));
    assert_eq!((WARNINGS.take(), ERRORS.take()), (vec![], vec![]));
}
