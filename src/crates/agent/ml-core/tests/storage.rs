//! The rows, the age limits and the files of ml.db.

use std::fs;

use nd_ml_core::Model;
use nd_ml_core::dbfile::{Corruption, DbFiles, Sentinel, Startup};
use nd_ml_core::storage::{
    ModelRow, delete_before_cutoff, load_after_cutoff, needs_migration, prune_after_cutoff,
};

#[test]
fn rows_round_trip_and_bad_times_are_skipped() {
    let model = Model {
        centers: [[1.0; 6], [2.0; 6]],
        min_dist: 1.5,
        max_dist: 9.5,
        after: 3_000_000_000,
        before: u32::MAX,
    };
    let row = ModelRow::from(&model);
    assert_eq!(row.to_model(), Some(model));
    assert_eq!(ModelRow { after: -1, ..row }.to_model(), None);
    assert_eq!(
        ModelRow {
            before: 1 << 32,
            ..row
        }
        .to_model(),
        None
    );
}

/// C: the version loop of `migrate_database()`, then the pragma check of
/// `do_ml_migration_v1_v2()`.
#[test]
fn only_an_older_database_without_incremental_vacuum_is_migrated() {
    assert!(needs_migration(0, 0));
    assert!(needs_migration(1, 1));
    assert!(!needs_migration(1, 2));
    assert!(!needs_migration(2, 0));
    assert!(!needs_migration(3, 0));
}

#[test]
fn age_limits_are_signed() {
    let model = Model {
        before: 4600,
        ..Model::default()
    };
    assert_eq!(delete_before_cutoff(&model, 18, 10800), 4600 - 18 * 10800);
    assert_eq!(load_after_cutoff(1_000_000, 18, 10800), 1_000_000 - 194_400);
    assert_eq!(prune_after_cutoff(1_000_000, 604_800), 395_200);
}

#[test]
fn corruption_creates_the_sentinel_once() {
    let dir = tempfile::tempdir().unwrap();
    let files = DbFiles::new(dir.path());
    // SQLITE_BUSY
    assert!(matches!(files.check(5), Corruption::No));
    assert!(!files.is_unusable());
    // SQLITE_CORRUPT_VTAB
    assert!(matches!(
        files.check(11 | (1 << 8)),
        Corruption::Found(Sentinel::Created)
    ));
    assert!(files.is_unusable());
    assert!(matches!(files.check(26), Corruption::AlreadyKnown));
    assert!(dir.path().join(".ml.db.delete").exists());

    let again = DbFiles::new(dir.path());
    assert!(matches!(
        again.check(26),
        Corruption::Found(Sentinel::AlreadyPresent)
    ));
}

#[test]
fn startup_without_a_sentinel_touches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ml.db"), "db").unwrap();
    let files = DbFiles::new(dir.path());
    assert!(matches!(files.startup(1), Startup::Open));
    assert!(files.db_path().exists());
}

#[test]
fn startup_renames_a_corrupt_database() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["ml.db", "ml.db-wal", "ml.db-shm", ".ml.db.delete"] {
        fs::write(dir.path().join(name), name).unwrap();
    }
    let files = DbFiles::new(dir.path());
    let Startup::Quarantined(bad) = files.startup(42) else {
        panic!("not quarantined");
    };
    assert_eq!(bad, dir.path().join("ml.db.bad.42"));
    assert_eq!(fs::read_to_string(bad).unwrap(), "ml.db");
    for name in ["ml.db", "ml.db-wal", "ml.db-shm", ".ml.db.delete"] {
        assert!(!dir.path().join(name).exists(), "{name}");
    }
}

#[test]
fn a_failed_rename_restores_the_sentinel() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".ml.db.delete"), "").unwrap();
    fs::write(dir.path().join("ml.db"), "db").unwrap();
    // A file cannot be renamed over a directory.
    fs::create_dir(dir.path().join("ml.db.bad.42")).unwrap();
    let files = DbFiles::new(dir.path());
    assert!(matches!(
        files.startup(42),
        Startup::QuarantineFailed {
            sentinel: Sentinel::Created,
            ..
        }
    ));
    assert!(dir.path().join(".ml.db.delete").exists());
    assert!(!files.is_unusable());
}

#[test]
fn a_sentinel_that_cannot_be_removed_disables_the_database() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".ml.db.delete")).unwrap();
    fs::write(dir.path().join("ml.db"), "db").unwrap();
    let files = DbFiles::new(dir.path());
    assert!(matches!(files.startup(1), Startup::Skip(_)));
    assert!(files.is_unusable());
    assert!(files.db_path().exists());
}
