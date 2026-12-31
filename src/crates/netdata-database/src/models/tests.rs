// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{
    settings,
    told::listener::{self, COUNTS, ERRORS, WARNINGS},
};
use rusqlite::Connection;
use std::{io::Write as _, thread};
use tempfile::TempDir;

const NOW_S: i64 = 1_800_000_000;
const NOW_US: u64 = 1_800_000_000_000_000;

fn directory() -> TempDir {
    settings::set_usual();
    TempDir::new().unwrap()
}

fn open(directory: &TempDir) -> Models {
    Models::open(directory.path(), NOW_US)
}

/// Each of its numbers is another one.
fn model(dimension: u8, after: i64, before: i64) -> Model {
    let mut model = Model {
        dimension: [dimension; 16],
        after,
        before,
        min_dist: 0.1,
        max_dist: 0.2,
        ..Model::default()
    };
    for (number, value) in (3..).zip(model.centers.as_flattened_mut()) {
        *value = f64::from(number) / 10.0 + before as f64;
    }
    model
}

fn store(models: &Models, batch: &[Model]) -> Result<(), Failure> {
    models.store(batch, 1000, 0, 0, NOW_S)
}

fn load(models: &Models, dimension: u8, after: i64, most: usize) -> Vec<Model> {
    let mut found = Vec::new();
    let result = models.load(&[dimension; 16], after, most, |model| found.push(model));
    assert_eq!(result, Ok(()));
    found
}

fn names(directory: &TempDir) -> Vec<String> {
    let entries = fs::read_dir(directory.path()).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_dimension_gets_its_newest_models_back() {
    let directory = directory();
    let models = open(&directory);
    let batch = [30, 10, 20, 40].map(|after| model(1, after, after + 100));
    let other = model(2, 20, 120);
    assert_eq!(store(&models, &batch), Ok(()));
    assert_eq!(store(&models, &[other]), Ok(()));
    let check = |models: &Models| {
        assert_eq!(
            load(models, 1, 0, 9),
            [batch[1], batch[2], batch[0], batch[3]]
        );
        assert_eq!(load(models, 1, 20, 9), [batch[2], batch[0], batch[3]]);
        assert_eq!(load(models, 1, 0, 2), [batch[0], batch[3]]);
        assert_eq!(load(models, 2, 0, 9), [other]);
        assert_eq!(load(models, 3, 0, 9), []);
    };
    check(&models);
    models.close(Duration::MAX);
    assert_eq!(names(&directory), ["ml.db"]);
    check(&open(&directory));
}

#[test]
fn a_model_replaces_older_ones() {
    let directory = directory();
    let models = open(&directory);
    let batch = [
        model(1, 10, 500),
        model(1, 20, 501),
        model(2, 10, 500),
        model(2, 10, 400),
        // 1000 s after the second, which stays, and the one of the other dimension does too
        model(1, 30, 1501),
    ];
    assert_eq!(store(&models, &batch), Ok(()));
    assert_eq!(load(&models, 1, 0, 9), [batch[1], batch[4]]);
    assert_eq!(load(&models, 2, 0, 9), [batch[3]]);

    // near 1970 the time before which they are deleted is below 0
    let early = [model(3, 0, 0), model(3, 1000, 4600)];
    assert_eq!(models.store(&early, 194_400, 0, 0, NOW_S), Ok(()));
    assert_eq!(load(&models, 3, 0, 9), early);
}

#[test]
fn old_models_of_all_dimensions_are_cleaned_in_parts() {
    let directory = directory();
    let models = open(&directory);
    let batch = [1, 2, 3, 4].map(|number| model(number, 100, 200));
    let new = model(5, 101, 200);
    assert_eq!(store(&models, &batch), Ok(()));
    assert_eq!(models.store(&[new], 1000, 101, 3, NOW_S), Ok(()));
    let left = |models: &Models| {
        (1..=5)
            .map(|number| load(models, number, 0, 9).len())
            .sum::<usize>()
    };
    assert_eq!(left(&models), 2);
    assert_eq!(models.store(&[new], 1000, 101, 3, NOW_S), Ok(()));
    assert_eq!(left(&models), 1);
}

#[test]
fn a_batch_is_stored_whole_or_not_at_all() {
    let directory = directory();
    let models = open(&directory);
    assert_eq!(store(&models, &[model(1, 10, 100)]), Ok(()));
    let other = Connection::open(directory.path().join("ml.db")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON models WHEN new.after = 30 BEGIN SELECT RAISE(ABORT, 'no'); END";
    other.execute_batch(refuse).unwrap();
    let batch = [model(1, 20, 100), model(1, 30, 100)];
    assert!(store(&models, &batch).is_err());
    assert_eq!(load(&models, 1, 0, 9), [model(1, 10, 100)]);
    assert_eq!(store(&models, &batch[..1]), Ok(()));
    assert_eq!(load(&models, 1, 0, 9).len(), 2);
}

#[test]
fn who_loads_does_not_wait_for_who_stores() {
    let directory = directory();
    let models = open(&directory);
    assert_eq!(store(&models, &[model(1, 10, 100)]), Ok(()));
    let hold = |_: &mut _| {
        thread::scope(|scope| {
            let loader = scope.spawn(|| load(&models, 1, 0, 9).len());
            assert_eq!(loader.join().unwrap(), 1);
        });
        Ok(())
    };
    models.database.write(hold).unwrap();
}

#[test]
fn a_damaged_file_is_not_asked_again_and_the_next_start_has_a_new_one() {
    let directory = directory();
    let models = open(&directory);
    let many: Vec<_> = (0..200).map(|number| model(number, 10, 100)).collect();
    assert_eq!(store(&models, &many), Ok(()));
    models.close(Duration::MAX);
    // after the start, which reads the file for the statistics of SQLite
    let models = open(&directory);
    let path = directory.path().join("ml.db");
    let mut data = fs::read(&path).unwrap();
    data[4 * 4096..].fill(b'x');
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    (&file).write_all(&data).unwrap();
    assert_eq!(WARNINGS.take(), [""; 0]);

    let ask = || models.load(&[7; 16], 0, 9, |_| panic!("there is nothing to be read"));
    assert_eq!(ask(), Err(Failure::Damaged));
    assert_eq!(names(&directory)[0], ".ml.db.delete");
    assert!(WARNINGS.take()[0].contains("damaged"));
    COUNTS.take();
    assert_eq!(ask(), Err(Failure::Damaged));
    assert!(store(&models, &many).is_err());
    let counts = COUNTS.take();
    assert_eq!((counts.ok, counts.failed), (0, 0));
    models.close(Duration::MAX);

    let models = open(&directory);
    let aside = format!("ml.db.bad.{NOW_US}");
    assert_eq!(
        names(&directory),
        ["ml.db", "ml.db-shm", "ml.db-wal", &aside]
    );
    let aside = fs::read(directory.path().join(aside)).unwrap();
    assert!(aside.ends_with(&[b'x'; 4096]));
    assert_eq!(load(&models, 7, 0, 9), []);
    assert_eq!(store(&models, &many), Ok(()));
    ERRORS.take();
}

#[test]
fn a_mark_that_cannot_be_removed_leaves_all_as_it_is() {
    let directory = directory();
    open(&directory).close(Duration::MAX);
    let before = fs::read(directory.path().join("ml.db")).unwrap();
    // `remove_file` does not remove a directory
    fs::create_dir(directory.path().join(".ml.db.delete")).unwrap();
    let models = open(&directory);
    assert!(store(&models, &[model(1, 10, 100)]).is_err());
    models.close(Duration::MAX);
    assert_eq!(names(&directory), [".ml.db.delete", "ml.db"]);
    assert_eq!(fs::read(directory.path().join("ml.db")).unwrap(), before);
    assert!(ERRORS.take()[0].contains("Remove both files"));
}

#[test]
fn a_file_that_cannot_be_set_aside_is_tried_again() {
    let directory = directory();
    open(&directory).close(Duration::MAX);
    fs::write(directory.path().join(".ml.db.delete"), "").unwrap();
    // a directory of the new name with something in it
    let aside = directory.path().join(format!("ml.db.bad.{NOW_US}"));
    fs::create_dir_all(aside.join("full")).unwrap();
    open(&directory);
    assert!(directory.path().join(".ml.db.delete").exists());
    assert!(ERRORS.take()[0].contains("The next start tries again"));
}

/// Moves the clock that nobody sets.
fn later(us: u64) {
    let now = &listener::NOW_US;
    now.set(now.get() + us);
}

/// Another program that holds the lock of `ml.db`.
fn locked(directory: &TempDir) -> Connection {
    let other = Connection::open(directory.path().join("ml.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    other
}

#[test]
fn a_file_that_is_locked_at_the_start_opens_later() {
    let directory = directory();
    let models = open(&directory);
    assert_eq!(store(&models, &[model(1, 10, 100)]), Ok(()));
    models.close(Duration::MAX);
    let ask = |models: &Models| models.load(&[1; 16], 0, 9, |_| ());

    let other = locked(&directory);
    let models = open(&directory);
    assert_eq!(ask(&models), Err(Failure::NotOpenYet));
    other.execute_batch("ROLLBACK").unwrap();
    // who loads comes often, so not each one tries
    assert_eq!(ask(&models), Err(Failure::NotOpenYet));
    later(OPEN_EVERY_US);
    assert_eq!(load(&models, 1, 0, 9).len(), 1);
    models.close(Duration::MAX);

    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let models = open(&directory);
    let batch = [model(2, 10, 100)];
    assert_eq!(store(&models, &batch), Err(Failure::NotOpenYet));
    later(ASK_AGAIN_FOR_US + 1);
    assert_eq!(ask(&models), Err(Failure::Closed));
    other.execute_batch("ROLLBACK").unwrap();
    // who stores comes seldom, so each one tries
    assert_eq!(store(&models, &batch), Ok(()));
    assert_eq!(load(&models, 1, 0, 9).len(), 1);
}

#[test]
fn a_file_that_did_not_open_is_not_tried_after_the_end() {
    let directory = directory();
    open(&directory).close(Duration::MAX);
    let other = locked(&directory);
    let models = open(&directory);
    other.execute_batch("ROLLBACK").unwrap();
    assert_eq!(models.close(Duration::MAX), Closing::Done);
    let batch = [model(1, 10, 100)];
    assert_eq!(store(&models, &batch), Err(Failure::Closed));
}

#[test]
fn nothing_is_asked_after_the_end() {
    let directory = directory();
    let models = open(&directory);
    models.close(Duration::MAX);
    assert!(store(&models, &[model(1, 10, 100)]).is_err());
    assert_eq!(models.load(&[1; 16], 0, 9, |_| ()), Err(Failure::Closed));
}

#[test]
fn the_end_does_not_wait_for_ever() {
    let directory = directory();
    let models = open(&directory);
    let hold = |_: &mut _| {
        thread::scope(|scope| {
            let end = scope.spawn(|| {
                models
                    .database
                    .close(Duration::from_millis(50), Duration::MAX);
                WARNINGS.take()
            });
            assert!(end.join().unwrap()[0].contains("ml.db: it is still in use"));
        });
        Ok(())
    };
    models.database.write(hold).unwrap();
    assert_eq!(store(&models, &[model(1, 10, 100)]), Ok(()));
}

#[test]
fn free_pages_go_back_to_the_disk() {
    let directory = directory();
    let models = open(&directory);
    let pages = || {
        let file = Connection::open(directory.path().join("ml.db")).unwrap();
        let ask = |sql| file.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
        (ask("PRAGMA page_count"), ask("PRAGMA freelist_count"))
    };
    let many: Vec<_> = (0..=255).map(|number| model(number, 10, 100)).collect();
    assert_eq!(store(&models, &many), Ok(()));
    let (full, free) = pages();
    assert!(full > 10 && free == 0, "{full} {free}");
    // it looked at the pages in this minute already
    let delete = |now_s| models.store(&[model(1, 20, 100)], 1000, 20, 1000, now_s);
    assert_eq!(delete(NOW_S + 59), Ok(()));
    let (all, free) = pages();
    assert!(all == full && free > 10, "{all} {free}");
    assert_eq!(delete(NOW_S + 60), Ok(()));
    assert_eq!(pages(), (full - free / 10, free - free / 10));
}

#[test]
fn the_last_models_are_stored_and_nothing_else_is_done() {
    let directory = directory();
    let models = open(&directory);
    let file = directory.path().join("ml.db");
    let pages = || {
        let file = Connection::open(&file).unwrap();
        file.query_row("PRAGMA page_count", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let size = || fs::metadata(&file).unwrap().len();
    let many: Vec<_> = (0..=255).map(|number| model(number, 10, 100)).collect();
    assert_eq!(store(&models, &many), Ok(()));
    let full = pages();
    models.store_only();

    // as many as would be cleaned and copied before, and a minute later
    let clean = models.store(&[model(1, 20, 100)], 1000, 20, 1000, NOW_S + 60);
    assert_eq!(clean, Ok(()));
    assert_eq!(pages(), full);
    let many = (0..40_000_u32).map(|number| {
        let mut model = model(2, 10, 100);
        model.dimension[..4].copy_from_slice(&number.to_le_bytes());
        model
    });
    let many: Vec<_> = many.collect();
    let end = models.store(&many, 1000, 0, 0, NOW_S + 120);
    assert_eq!(end, Ok(()));
    let log = fs::metadata(directory.path().join("ml.db-wal"))
        .unwrap()
        .len();
    assert!(size() < 1_000_000 && log > 5_000_000, "{} {log}", size());
    let last = many[39_999].dimension;
    let mut count = 0;
    assert_eq!(models.load(&last, 0, 9, |_| count += 1), Ok(()));
    assert_eq!(count, 1);

    assert_eq!(models.close(Duration::MAX), Closing::Done);
    assert!(size() > 5_000_000);
}

/// As an older Agent, or somebody with a tool, could have written them.
#[test]
fn odd_values_are_read_as_c_did() {
    let directory = directory();
    let models = open(&directory);
    let other = Connection::open(directory.path().join("ml.db")).unwrap();
    let insert =
        "INSERT INTO models VALUES (?1, 10, NULL, 'x', '1.5', 7, x'3862', 0,0,0,0,0,0,0,0,0,0)";
    other.execute(insert, [[1_u8; 16]]).unwrap();
    let mut expected = Model {
        dimension: [1; 16],
        after: 10,
        max_dist: 1.5,
        ..Model::default()
    };
    expected.centers[0][..2].copy_from_slice(&[7.0, 8.0]);
    assert_eq!(load(&models, 1, 0, 9), [expected]);
}

#[test]
fn without_a_wal_who_stores_waits_for_who_loads() {
    let directory = directory();
    settings::set_no_wal();
    let models = open(&directory);
    assert_eq!(store(&models, &[model(1, 10, 110)]), Ok(()));
    thread::scope(|scope| {
        let mut other = None;
        let result = models.load(&[1; 16], 0, 9, |_| {
            other = Some(scope.spawn(|| store(&models, &[model(2, 10, 110)])));
            // longer than SQLite waits for another connection
            thread::sleep(Duration::from_millis(1300));
        });
        assert_eq!(result, Ok(()));
        assert_eq!(other.unwrap().join().unwrap(), Ok(()));
    });
    assert_eq!(load(&models, 2, 0, 9), [model(2, 10, 110)]);
    assert!(!names(&directory).contains(&"ml.db-wal".into()));
}
