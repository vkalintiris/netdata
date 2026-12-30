// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    settings,
    told::{
        SqlCounts,
        listener::{COUNTS, ERRORS, NOW_US},
    },
};
use rusqlite::Connection;
use tempfile::TempDir;

const RULE: Uuid = Uuid::from_u128(7);

fn file() -> (TempDir, Alerts) {
    settings::set_usual();
    let directory = TempDir::new().unwrap();
    let alerts = Alerts::new(directory.path());
    (directory, alerts)
}

fn transition(id: i64) -> Transition<'static> {
    Transition {
        id,
        uuid: Uuid::from_u128(id as u128),
        alert: 1,
        node: "node",
        definition: RULE,
        record: "record",
    }
}

/// Another program that has the file.
fn other(directory: &TempDir) -> Connection {
    Connection::open(directory.path().join("alerts.db")).unwrap()
}

fn ids(alerts: &Alerts) -> Vec<i64> {
    let connection = Connection::open(alerts.file.path()).unwrap();
    let mut statement = connection
        .prepare("SELECT id FROM transition ORDER BY id")
        .unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

fn errors() -> Vec<String> {
    ERRORS.take()
}

#[test]
fn what_is_written_is_read_after_a_restart() {
    let (_directory, alerts) = file();
    assert_eq!(alerts.open(Mode::Existing).err(), Some(Failure::Missing));
    let mut store = alerts.open(Mode::Create).unwrap();
    // above what a signed number has
    let rule = u64::MAX - 1;
    store
        .write(|new| {
            new.put_alert(1, rule, 20, RULE, "{\"a\":\"é\"}")?;
            new.put_alert(u32::MAX, 5, 0, RULE, "second")?;
            new.put_definition(RULE, "first")?;
            new.put_definition(RULE, "ignored")?;
            new.put_transition(&transition(20))?;
            new.put_mail(1, "mail")?;
            new.put_files([("b", "2"), ("a", "")])?;
            new.put_rules("rules")
        })
        .unwrap();
    drop(store);

    let mut store = alerts.open(Mode::Existing).unwrap();
    let alert = |rule, state: &str| (rule, state.to_owned());
    let stored = [alert(rule, "{\"a\":\"é\"}"), alert(5, "second")];
    assert_eq!(store.alerts().unwrap(), stored);
    assert_eq!(store.mails().unwrap(), [(1, "mail".into())]);
    assert_eq!(store.last_transition(), Ok(20));
    assert_eq!(store.rules().unwrap().as_deref(), Some("rules"));
    let files = [("a", ""), ("b", "2")].map(|(name, text)| (name.into(), text.into()));
    assert_eq!(store.files().unwrap(), files);
    assert_eq!(alerts.definition(RULE).unwrap().as_deref(), Some("first"));
    assert_eq!(alerts.definition(Uuid::nil()), Ok(None));

    store
        .write(|new| {
            new.forget_alerts()?;
            new.put_files([("c", "3")])
        })
        .unwrap();
    assert!(store.alerts().unwrap().is_empty() && store.mails().unwrap().is_empty());
    assert_eq!(store.files().unwrap(), [("c".into(), "3".into())]);
    assert_eq!(errors(), [""; 0]);
}

#[test]
fn what_changed_replaces_what_was_there() {
    let (_directory, alerts) = file();
    let mut store = alerts.open(Mode::Create).unwrap();
    let mut write = |transition: &Transition<'_>, state: &str| {
        (1..=3).try_for_each(|alert| {
            new_alert(&mut store, alert, state)?;
            store.write(|new| new.put_transition(transition))
        })
    };
    write(&transition(5), "old").unwrap();
    let again = Transition {
        record: "new",
        ..transition(5)
    };
    write(&again, "new").unwrap();
    store
        .write(|new| new.put_transition(&transition(4)))
        .unwrap();
    assert_eq!(store.last_transition(), Ok(5));
    let mut records = Vec::new();
    let of = Uuid::from_u128(5);
    alerts
        .transition(of, |one| records.push(one.record))
        .unwrap();
    assert_eq!(records, ["new"]);

    store
        .write(|new| {
            new.delete_alert(2)?;
            new.delete_mail(1)
        })
        .unwrap();
    assert_eq!(
        store.alerts().unwrap(),
        [1, 3].map(|rule| (rule, "new".into()))
    );
    assert_eq!(
        store.mails().unwrap(),
        [2, 3].map(|alert| (alert, "new".into()))
    );
}

/// With a rule of the same number, and a mail.
fn new_alert(store: &mut Store, id: u32, state: &str) -> Result<(), Failure> {
    store.write(|new| {
        new.put_alert(id, id.into(), 0, RULE, state)?;
        new.put_mail(id, state)
    })
}

#[test]
fn the_log_is_read_from_the_newest_on() {
    let (_directory, alerts) = file();
    let read = |ids, most| {
        let mut found = Vec::new();
        let visit = |logged: Logged| {
            found.push((logged.sent_ms, logged.exit_code));
            found.len() < most
        };
        alerts.transitions(ids, visit).unwrap();
        found
    };
    assert_eq!(read(0..=9, 9), []);
    let mut store = alerts.open(Mode::Create).unwrap();
    let write = |new: &Change<'_>| {
        (1..=4).try_for_each(|id| new.put_transition(&transition(id)))?;
        (1..=3).try_for_each(|id| new.note_sent(id, id * 10, -1))
    };
    store.write(write).unwrap();
    // the last one was not sent
    assert_eq!(read(2..=9, 9), [(0, 0), (30, -1), (20, -1)]);
    assert_eq!(read(1..=3, 2), [(30, -1), (20, -1)]);

    let mut found = Vec::new();
    let of = |id: u128| Uuid::from_u128(id);
    alerts
        .transition(of(3), |one| found.push(one.sent_ms))
        .unwrap();
    alerts
        .transition(of(5), |one| found.push(one.sent_ms))
        .unwrap();
    assert_eq!(found, [30]);

    alerts.end_readers();
    assert_eq!(read(1..=9, 9), []);
}

#[test]
fn the_log_is_cleaned() {
    let (_directory, alerts) = file();
    let mut store = alerts.open(Mode::Create).unwrap();
    let [unused, of_transition] = [8, 9].map(Uuid::from_u128);
    store
        .write(|new| {
            (1..=4).try_for_each(|id| new.put_transition(&transition(id)))?;
            // the last transition of an alert that is still there
            new.put_alert(1, 1, 2, RULE, "")?;
            new.put_definition(RULE, "used")?;
            new.put_definition(unused, "unused")?;
            new.put_definition(of_transition, "used")?;
            new.put_transition(&Transition {
                definition: of_transition,
                ..transition(5)
            })?;
            new.delete_before(4)
        })
        .unwrap();
    assert_eq!(ids(&alerts), [2, 4, 5]);
    assert_eq!(alerts.definition(unused), Ok(None));
    for used in [RULE, of_transition] {
        assert!(alerts.definition(used).unwrap().is_some());
    }
}

#[test]
fn a_change_that_fails_leaves_nothing() {
    let (_directory, alerts) = file();
    let mut store = alerts.open(Mode::Create).unwrap();
    let half = |new: &Change<'_>| {
        new.put_transition(&transition(1))?;
        Err(Failure::Failed)
    };
    assert_eq!(store.write(half), Err(Failure::Failed));
    assert_eq!(ids(&alerts), []);
    // and the next one is not inside it
    let whole = |new: &Change<'_>| new.put_transition(&transition(2));
    store.write(whole).unwrap();
    assert_eq!(ids(&alerts), [2]);
}

#[test]
fn a_reader_sees_what_is_committed_and_nobody_waits() {
    let (_directory, alerts) = file();
    let mut store = alerts.open(Mode::Create).unwrap();
    let add = |id| move |new: &Change<'_>| new.put_transition(&transition(id));
    store.write(add(1)).unwrap();
    let count = |alerts: &Alerts| {
        let mut count = 0;
        let visit = |_| {
            count += 1;
            true
        };
        alerts.transitions(0..=9, visit).unwrap();
        count
    };
    store
        .write(|new| {
            new.put_transition(&transition(2))?;
            assert_eq!(count(&alerts), 1);
            Ok(())
        })
        .unwrap();
    // a commit while somebody reads
    let mut seen = 0;
    let visit = |_| {
        if seen == 0 {
            store.write(add(3)).unwrap();
        }
        seen += 1;
        true
    };
    alerts.transitions(0..=9, visit).unwrap();
    assert_eq!((seen, count(&alerts)), (2, 3));
}

#[test]
fn the_file_has_the_settings() {
    let (directory, alerts) = file();
    let store = alerts.open(Mode::Create).unwrap();
    let ask = |name: &str| -> i64 {
        let ask =
            |connection: &Connection| connection.pragma_query_value(None, name, |row| row.get(0));
        ask(store.0.connection()).unwrap()
    };
    // INCREMENTAL, FULL, MEMORY
    assert_eq!(
        ["auto_vacuum", "synchronous", "temp_store"].map(ask),
        [2, 2, 2]
    );
    assert_eq!(
        ["user_version", "cache_size", "journal_size_limit"].map(ask),
        [1, -2000, 16 << 20]
    );
    let mode: String = other(&directory)
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
}

#[test]
fn a_damaged_file_is_told_once_and_set_aside() {
    let (directory, alerts) = file();
    let path = directory.path().join("alerts.db");
    fs::write(&path, b"junk".repeat(5000)).unwrap();
    assert_eq!(
        alerts.open(Mode::Existing).err(),
        Some(Failure::NotADatabase)
    );
    let told = errors();
    assert_eq!(told.len(), 1, "{told:?}");
    let line = "SQL: alerts.db: file is not a database: error 26, in: PRAGMA auto_vacuum=";
    assert!(told[0].starts_with(line), "{told:?}");

    assert!(alerts.open(Mode::Existing).is_err());
    assert_eq!(errors(), [""; 0], "at most one a minute");
    NOW_US.set(NOW_US.get() + 60_000_000);
    assert!(alerts.open(Mode::Existing).is_err());
    assert_eq!(errors().len(), 1);

    fs::write(
        directory.path().join("alerts.db.bad-wal"),
        "of an earlier one",
    )
    .unwrap();
    alerts.set_aside(|text| panic!("{text}"));
    let names = fs::read_dir(directory.path()).unwrap();
    let names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(names, ["alerts.db.bad"]);
    alerts.open(Mode::Create).unwrap();

    fs::remove_file(directory.path().join("alerts.db.bad")).unwrap();
    fs::create_dir_all(directory.path().join("alerts.db.bad/full")).unwrap();
    let mut told = Vec::new();
    alerts.set_aside(|text| told.push(text.to_owned()));
    assert!(told[0].starts_with("cannot rename "), "{told:?}");
}

#[test]
fn a_file_that_another_program_holds_is_waited_for() {
    let (directory, alerts) = file();
    let mut store = alerts.open(Mode::Create).unwrap();
    let other = other(&directory);
    COUNTS.take();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let add = |new: &Change<'_>| new.put_transition(&transition(1));
    assert_eq!(store.write(add), Err(Failure::Failed));
    let busy = SqlCounts {
        failed: 1,
        busy: 1,
        ..SqlCounts::default()
    };
    assert_eq!(COUNTS.take(), busy);
    assert!(errors()[0].contains("database is locked: error 5, in: BEGIN IMMEDIATE"));

    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            other.execute_batch("COMMIT").unwrap();
        });
        store.write(add).unwrap();
    });
}

#[test]
fn the_charts_of_the_agent_count_each_statement() {
    let (_directory, alerts) = file();
    let mut store = alerts.open(Mode::Create).unwrap();
    COUNTS.take();
    let write = |new: &Change<'_>| {
        new.put_transition(&transition(1))?;
        new.put_transition(&transition(2))
    };
    store.write(write).unwrap();
    alerts.transitions(0..=9, |_| true).unwrap();
    // with BEGIN and COMMIT, and two settings of the connection that reads
    let expected = SqlCounts {
        ok: 7,
        rows: 2,
        ..SqlCounts::default()
    };
    assert_eq!(COUNTS.take(), expected);
}
