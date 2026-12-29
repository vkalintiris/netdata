// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{settings, told::listener::ERRORS, turns::Turns};
use rusqlite::Connection;
use tempfile::TempDir;

fn open(count: u32) -> (TempDir, Meta, Connection) {
    settings::set_usual();
    let directory = TempDir::new().unwrap();
    let meta = Meta::open(Some(directory.path()), Box::leak(Box::<Turns>::default())).unwrap();
    let writer = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    writer.execute_batch("BEGIN").unwrap();
    for number in 0..count {
        let sql = "INSERT INTO dimension (dim_id, id) VALUES (?, 'd')";
        writer.execute(sql, [id(number)]).unwrap();
    }
    writer.execute_batch("COMMIT").unwrap();
    (directory, meta, writer)
}

fn id(number: u32) -> [u8; 16] {
    let mut id = [1; 16];
    id[..4].copy_from_slice(&number.to_be_bytes());
    id
}

fn all(meta: &Meta) -> (Result<(), Failure>, Vec<usize>, Vec<[u8; 16]>) {
    let (mut blocks, mut found) = (Vec::new(), Vec::new());
    let result = all_dimensions(meta, |block| {
        blocks.push(block.len());
        found.extend_from_slice(block);
    });
    found.sort_unstable();
    (result, blocks, found)
}

#[test]
fn each_dimension_comes_once() {
    for (count, blocks) in [
        (0, vec![]),
        (5, vec![5]),
        (1024, vec![1024]),
        (2050, vec![1024, 1024, 2]),
    ] {
        let (_directory, meta, _writer) = open(count);
        assert_eq!(all(&meta), (Ok(()), blocks, (0..count).map(id).collect()));
    }
}

#[test]
fn a_row_with_a_bad_uuid_is_left_out() {
    let (_directory, meta, writer) = open(3);
    let bad = "INSERT INTO dimension (dim_id) VALUES (NULL), (x'12'), (5)";
    writer.execute_batch(bad).unwrap();
    assert_eq!(all(&meta), (Ok(()), vec![3], (0..3).map(id).collect()));
}

/// The storage engine starts while others use the file.
#[test]
fn it_waits_for_nobody() {
    let (_directory, meta, writer) = open(3);
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut found = 0;
    let result = all_dimensions(&meta, |block| {
        found += block.len();
        assert_eq!(all(&meta).0, Ok(()));
    });
    assert_eq!((result, found), (Ok(()), 3));
}

#[test]
fn a_failure_is_said() {
    let (_directory, meta, writer) = open(3);
    writer.execute_batch("DROP TABLE dimension").unwrap();
    assert_eq!(all(&meta), (Err(Failure::Failed), vec![], vec![]));
    assert!(ERRORS.take()[0].contains("no such table"));
}
