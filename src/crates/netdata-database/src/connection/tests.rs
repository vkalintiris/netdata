// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::told::listener::ERRORS;
use rusqlite::StatementStatus;
use tempfile::TempDir;

/// Gives a file with this table to `test`.
fn with(table: &'static str, test: impl FnOnce(&Arc<File>, Writer)) {
    settings::set_usual();
    let directory = TempDir::new().unwrap();
    let file = File::new(directory.path().join("some.db"));
    let writer = file.write().unwrap();
    writer.set_up(1, None).unwrap();
    writer.work().run(table, []).unwrap();
    test(&file, writer);
}

fn numbers(work: &Work<'_>) -> Vec<i64> {
    let mut found = Vec::new();
    let sql = "SELECT a FROM t ORDER BY rowid";
    work.each(sql, [], |row| {
        found.extend(row.get::<_, i64>(0));
        true
    })
    .unwrap();
    found
}

#[test]
fn a_failure_at_the_end_is_one() {
    let table =
        "CREATE TABLE t (a INTEGER PRIMARY KEY, b REFERENCES t (a) DEFERRABLE INITIALLY DEFERRED)";
    with(table, |file, mut writer| {
        writer.work().run("PRAGMA foreign_keys=ON", []).unwrap();
        // only COMMIT sees that there is no 7
        let bad = writer.write(|work| work.run("INSERT INTO t VALUES (1, 7)", []));
        assert_eq!(bad, Err(Failure::Failed));
        assert!(ERRORS.take()[0].ends_with("error 787, in: COMMIT"));
        let good = writer.write(|work| work.run("INSERT INTO t VALUES (2, 2)", []));
        assert_eq!(good, Ok(()));
        assert_eq!(numbers(&file.read().unwrap().work()), [2]);
    });
}

#[test]
fn a_failure_in_the_middle_is_one() {
    with("CREATE TABLE t (a)", |file, writer| {
        let work = writer.work();
        work.run("INSERT INTO t VALUES (1), (-9223372036854775808), (3)", [])
            .unwrap();
        let mut seen = 0;
        let reader = file.read().unwrap();
        // the second has no positive number
        let result = reader.work().each("SELECT abs(a) FROM t", [], |_| {
            seen += 1;
            true
        });
        assert_eq!((result, seen), (Err(Failure::Failed), 1));
        assert!(ERRORS.take()[0].contains("integer overflow"));
    });
}

#[test]
fn a_reader_cannot_write() {
    with("CREATE TABLE t (a)", |file, writer| {
        let reader = file.read().unwrap();
        let insert = "INSERT INTO t VALUES (1)";
        assert_eq!(reader.work().run(insert, []), Err(Failure::Failed));
        assert_eq!(numbers(&writer.work()), []);
    });
}

/// SQLite makes them so beside a file that was read-only.
#[cfg(unix)]
#[test]
fn a_file_gives_its_rights_to_those_beside_it() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    with("CREATE TABLE t (a)", |file, writer| {
        let beside = |end: &str| PathBuf::from(format!("{}{end}", file.path().display()));
        let of = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let set = |path: &Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap()
        };
        writer.keep_log_at_end(true).unwrap();
        drop(writer);
        set(file.path(), 0o640);
        for end in ["-wal", "-shm"] {
            set(&beside(end), 0o444);
        }
        let writer = file.write().unwrap();
        assert!(writer.work().run("INSERT INTO t VALUES (1)", []).is_ok());
        assert_eq!(["-wal", "-shm"].map(|end| of(&beside(end))), [0o640; 2]);
        drop(writer);

        // what is not of SQLite stays, and so do the rights beside a file that is read-only
        let other = file.path().with_file_name("other");
        fs::write(&other, "").unwrap();
        set(&other, 0o444);
        let _ = fs::remove_file(beside("-wal"));
        symlink(&other, beside("-wal")).unwrap();
        let _ = file.write();
        assert_eq!(of(&other), 0o444);
        fs::remove_file(beside("-wal")).unwrap();
        fs::write(beside("-wal"), "").unwrap();
        set(&beside("-wal"), 0o444);
        set(file.path(), 0o444);
        let _ = file.write();
        assert_eq!(of(&beside("-wal")), 0o444);
    });
}

#[test]
fn a_reader_has_the_settings_for_its_memory() {
    with("CREATE TABLE t (a)", |file, writer| {
        let reader = file.read().unwrap();
        let number = |work: &Work<'_>, setting: &'static str| {
            let mut number = None;
            work.each(setting, [], |row| {
                number = row.get::<_, i64>(0).ok();
                true
            })
            .unwrap();
            number.unwrap()
        };
        for setting in ["PRAGMA temp_store", "PRAGMA cache_size"] {
            let value = number(&reader.work(), setting);
            assert_eq!(value, number(&writer.work(), setting));
        }
        // in memory, which is not the default
        assert_eq!(number(&reader.work(), "PRAGMA temp_store"), 2);
    });
}

/// SQLite compiles one with `LIKE` again for each value, if it may look at them.
#[test]
fn a_kept_statement_is_compiled_once() {
    with(
        "CREATE TABLE t (a TEXT COLLATE NOCASE UNIQUE)",
        |_, writer| {
            let sql = "SELECT a FROM t WHERE a LIKE ?";
            for text in ["a%", "b%", "%c"] {
                writer.work().run(sql, [text]).unwrap();
            }
            let kept = writer.connection().prepare_cached(sql).unwrap();
            assert_eq!(kept.get_status(StatementStatus::Run), 3);
            assert_eq!(kept.get_status(StatementStatus::RePrepare), 0);
        },
    );
}

#[test]
fn a_statement_that_another_thread_ends_is_no_error() {
    with("CREATE TABLE t (a)", |_, writer| {
        writer
            .work()
            .run("INSERT INTO t VALUES (1), (2)", [])
            .unwrap();
        let interrupt = writer.interrupt();
        let mut seen = 0;
        let result = writer.work().each("SELECT a FROM t", [], |_| {
            seen += 1;
            interrupt.interrupt();
            true
        });
        assert_eq!((result, seen), (Err(Failure::Closed), 1));
        assert!(ERRORS.take().is_empty());
    });
}
