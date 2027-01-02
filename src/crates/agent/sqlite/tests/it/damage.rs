// SPDX-License-Identifier: GPL-3.0-or-later
//! Damaged files and their markers. Compared with the C daemon of revision 6b3acfe8ab: a file that is no database, a damaged
//! page, the markers and what the next start does with them.

use std::{
    fs,
    io::{Seek, SeekFrom, Write},
    ops::ControlFlow,
    path::Path,
};

use nd_sqlite::{
    MlInitError, Recovery, analyze_meta, compact_meta, open_meta, open_ml, recover_meta,
};

use crate::support::{META, close, config, one, script};

const DELETE: &str = ".netdata-meta.db.delete";

const RECOVER: &str = ".netdata-meta.db.recover";

#[test]
fn a_file_that_is_no_database_is_replaced_by_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(META);
    let garbage = [0x5a_u8; 8192];
    fs::write(&path, garbage).unwrap();
    let failure = open_meta(&config(dir.path())).err().unwrap();
    assert_eq!(
        (failure.stage, failure.statement.as_str(), failure.code),
        ("meta_config", "PRAGMA auto_vacuum", 26)
    );
    assert_eq!(failure.recovery, Recovery::Requested);
    assert!(dir.path().join(DELETE).exists());

    close(open_meta(&config(dir.path())).unwrap());
    assert!(!dir.path().join(DELETE).exists());
    assert_eq!(
        fs::read(dir.path().join("netdata-meta.bad")).unwrap(),
        garbage
    );
    assert_eq!(one(&path, "PRAGMA user_version"), "20");
}

/// Makes a metadata database with many charts and overwrites one leaf page of their table.
fn damaged(dir: &Path) -> std::path::PathBuf {
    let path = dir.join(META);
    close(open_meta(&config(dir)).unwrap());
    script(
        &path,
        "insert into host(host_id, hostname) values(x'01', 'h');
         with recursive n(i) as (select 1 union all select i+1 from n where i < 3000)
         insert into chart(chart_id, host_id, type, title)
         select randomblob(16), x'01', 't', hex(randomblob(40)) from n;
         PRAGMA wal_checkpoint(TRUNCATE);",
    );
    let page: u64 = one(
        &path,
        "select pageno from dbstat where name = 'chart' and pagetype = 'leaf' limit 1 offset 20",
    )
    .parse()
    .unwrap();
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start((page - 1) * 4096)).unwrap();
    file.write_all(&[0x5a; 4096]).unwrap();
    path
}

#[test]
fn a_damaged_page_is_marked_by_the_statement_that_meets_it_and_recovered_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = damaged(dir.path());
    let meta = open_meta(&config(dir.path()));
    // the start itself may or may not read the damaged page
    if let Ok(meta) = meta {
        let conn = meta.lock().unwrap();
        let read = conn.query("SELECT title FROM chart", [], |_| ControlFlow::Continue(()));
        assert!(read.is_err());
        drop(conn);
        close(meta);
    }
    assert!(dir.path().join(RECOVER).exists());

    let meta = open_meta(&config(dir.path())).unwrap();
    close(meta);
    assert!(!dir.path().join(RECOVER).exists());
    assert_eq!(one(&path, "PRAGMA integrity_check"), "ok");
    assert_eq!(one(&path, "PRAGMA user_version"), "20");
    let charts: u32 = one(&path, "select count(*) from chart").parse().unwrap();
    assert!((2000..=3000).contains(&charts), "{charts}");
}

#[test]
fn the_command_line_recovers_compacts_and_analyzes() {
    let dir = tempfile::tempdir().unwrap();
    let path = damaged(dir.path());
    recover_meta(dir.path());
    assert_eq!(one(&path, "PRAGMA integrity_check"), "ok");
    assert!(!dir.path().join("netdata-meta-recover.db").exists());

    script(&path, "delete from chart where rowid > 10");
    let before = fs::metadata(&path).unwrap().len();
    compact_meta(&config(dir.path())).unwrap();
    assert!(fs::metadata(&path).unwrap().len() < before);
    analyze_meta(&config(dir.path())).unwrap();
    assert_eq!(one(&path, "select count(*) > 0 from sqlite_stat1"), "1");
}

#[test]
fn a_damaged_ml_database_is_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ml.db");
    let marker = dir.path().join(".ml.db.delete");
    fs::write(&path, [0x5a_u8; 8192]).unwrap();
    assert!(matches!(
        open_ml(&config(dir.path())),
        Err(MlInitError::Failed(_))
    ));
    assert!(marker.exists());

    let ml = open_ml(&config(dir.path())).unwrap();
    assert!(!marker.exists());
    let quarantined = fs::read_dir(dir.path())
        .unwrap()
        .filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("ml.db.bad.")
        })
        .count();
    assert_eq!(quarantined, 1);
    close(ml);
    assert_eq!(one(&path, "PRAGMA user_version"), "2");
}

#[test]
fn a_marker_that_cannot_be_removed_keeps_ml_closed() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join(".ml.db.delete")).unwrap();
    assert!(matches!(
        open_ml(&config(dir.path())),
        Err(MlInitError::MarkerStuck(_))
    ));
}
