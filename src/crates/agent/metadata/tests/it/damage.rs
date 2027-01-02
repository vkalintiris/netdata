// SPDX-License-Identifier: GPL-3.0-or-later
//! A database that is damaged.

use std::{
    fs,
    io::{Seek as _, SeekFrom, Write as _},
    ops::ControlFlow,
};

use nd_metadata::Error;

use crate::support::{CHILD, empty, stored_chart, stored_dimension};

#[test]
fn damage_that_a_reader_sees_requests_a_recovery() {
    let daemon = empty();
    daemon.apply(&[stored_chart(1, CHILD), stored_dimension(10, 1)]);
    // overwrites the first page of the dimension table and of each of its indexes
    let page_size = u64::try_from(daemon.count("PRAGMA page_size")).unwrap();
    let mut roots = Vec::new();
    {
        let db = daemon.meta.lock().unwrap();
        db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        db.query(
            "SELECT rootpage FROM sqlite_master WHERE tbl_name = 'dimension' AND rootpage > 0",
            [],
            |row| {
                roots.push(u64::try_from(row.get::<_, i64>(0).unwrap()).unwrap());
                ControlFlow::Continue(())
            },
        )
        .unwrap();
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(daemon.dir.path().join("netdata-meta.db"))
        .unwrap();
    let garbage = vec![0xAB; page_size as usize];
    for page in roots {
        file.seek(SeekFrom::Start((page - 1) * page_size)).unwrap();
        file.write_all(&garbage).unwrap();
    }

    let marker = daemon.dir.path().join(".netdata-meta.db.recover");
    assert!(!marker.exists());
    let read = daemon
        .reader()
        .for_each_dimension_id(|_| ControlFlow::Continue(()));
    assert!(matches!(read, Err(Error::Sqlite(_))), "{read:?}");
    assert!(marker.exists());
}
