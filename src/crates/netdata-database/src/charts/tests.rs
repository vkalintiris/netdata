// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{settings, told::listener::ERRORS, turns::Turns};
use rusqlite::Connection;
use std::fs;
use tempfile::TempDir;

const HOST: [u8; 16] = [7; 16];

/// The rows of a node that has two charts, and of another node.
const ROWS: &str = "
    INSERT INTO chart VALUES
        (x'22222222222222222222222222222222', x'07070707070707070707070707070707', 'disk', 'sda', NULL,
         NULL, 'disk.io', 'Title', 'KiB/s', 'plugin', 'module', 2000, 2, 3, 0, 0),
        (x'11111111111111111111111111111111', x'07070707070707070707070707070707', 'system', 'cpu', 'system.name',
         'family', 'system.cpu', CAST(x'ff00' AS TEXT), '%', 'plugin', 'module', 100, 1, 0, 0, 0),
        (x'33333333333333333333333333333333', x'08080808080808080808080808080808', 'system', 'cpu', NULL,
         NULL, 'system.cpu', '', '', '', '', 1, 1, 1, 0, 0);
    INSERT INTO dimension VALUES
        (x'000000000000000000000000000000a4', x'11111111111111111111111111111111', 'user', 'User', 1, 1, 1, 'hidden'),
        (x'000000000000000000000000000000a3', x'22222222222222222222222222222222', 'reads', 'reads', 1, 1, 0, NULL),
        (x'000000000000000000000000000000a2', x'11111111111111111111111111111111', 'idle', NULL, 1, 1, 2, 'obsolete'),
        (x'000000000000000000000000000000a1', x'33333333333333333333333333333333', 'user', 'user', 1, 1, 1, '');
    INSERT INTO chart_label VALUES
        (x'11111111111111111111111111111111', 2, 'b', 'two', 0),
        (x'11111111111111111111111111111111', 1, 'a', NULL, 0),
        (x'22222222222222222222222222222222', 1, 'c', 'three', 0);
";

fn directory() -> (TempDir, Connection) {
    settings::set_usual();
    let directory = TempDir::new().unwrap();
    drop(open(&directory));
    let writer = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    writer.execute_batch(ROWS).unwrap();
    (directory, writer)
}

fn open(directory: &TempDir) -> Meta {
    let turns = Box::leak(Box::<Turns>::default());
    Meta::open(Some(directory.path()), turns).unwrap()
}

fn dimension(last: u8) -> [u8; 16] {
    let mut uuid = [0; 16];
    uuid[15] = last;
    uuid
}

fn ids(charts: &Meta) -> (Result<bool, Failure>, Vec<String>) {
    let mut found = Vec::new();
    let result = charts.charts_of_host(&HOST, |chart| {
        found.push(String::from_utf8(chart.id.unwrap().into()).unwrap());
        true
    });
    (result, found)
}

#[test]
fn the_charts_of_a_node() {
    let (directory, _writer) = directory();
    let mut expected = vec![
        Chart {
            uuid: [0x11; 16],
            id: Some(b"system.cpu"),
            name: Some(b"system.name"),
            context: Some(b"system.cpu"),
            title: Some(b"\xff\0"),
            units: Some(b"%"),
            family: Some(b"family"),
            priority: 100,
            update_every: 1,
            chart_type: 0,
        },
        Chart {
            uuid: [0x22; 16],
            id: Some(b"disk.sda"),
            name: None,
            context: Some(b"disk.io"),
            title: Some(b"Title"),
            units: Some(b"KiB/s"),
            family: None,
            priority: 2000,
            update_every: 2,
            chart_type: 3,
        },
    ];
    let result = open(&directory).charts_of_host(&HOST, |chart| {
        assert_eq!(Some(chart), expected.pop().as_ref());
        true
    });
    assert_eq!((result, expected.len()), (Ok(true), 0));
}

#[test]
fn the_dimensions_of_a_node_come_in_the_order_in_which_they_were_made() {
    let (directory, _writer) = directory();
    let charts = open(&directory);
    let reads = Dimension {
        uuid: dimension(0xa3),
        id: Some(b"reads"),
        name: Some(b"reads"),
        chart: Some(b"disk.sda"),
        context: Some(b"disk.io"),
        algorithm: 0,
        is_hidden: false,
        order: 2,
    };
    let idle = Dimension {
        uuid: dimension(0xa2),
        id: Some(b"idle"),
        name: None,
        chart: Some(b"system.cpu"),
        context: Some(b"system.cpu"),
        algorithm: 2,
        is_hidden: false,
        order: 3,
    };
    let user = Dimension {
        uuid: dimension(0xa4),
        id: Some(b"user"),
        name: Some(b"User"),
        algorithm: 1,
        is_hidden: true,
        order: 1,
        ..idle
    };
    let mut expected = vec![idle, user, reads];
    let result = charts.dimensions_of_host(&HOST, |found| {
        assert_eq!(Some(found), expected.pop().as_ref());
        // on a connection of its own
        let order = charts.order_of_dimension(&found.uuid);
        assert_eq!(order, Ok(Some(found.order)));
        true
    });
    assert_eq!((result, expected.len()), (Ok(true), 0));
    assert_eq!(charts.order_of_dimension(&dimension(0xa9)), Ok(None));
}

#[test]
fn the_labels_of_a_chart() {
    let (directory, _writer) = directory();
    // SQLite may give them in any order
    let mut found = Vec::new();
    let result = open(&directory).labels(&[0x11; 16], |label| {
        found.push((
            label.key.map(<[u8]>::to_vec),
            label.value.map(<[u8]>::to_vec),
            label.source,
        ));
        true
    });
    found.sort_unstable();
    let expected = [
        (Some(b"a".into()), None, 1),
        (Some(b"b".into()), Some(b"two".into()), 2),
    ];
    assert_eq!((result, found), (Ok(true), expected.into()));
}

#[test]
fn who_loads_can_stop() {
    let (directory, _writer) = directory();
    let charts = open(&directory);
    let mut seen = 0;
    let mut stop = || {
        seen += 1;
        false
    };
    assert_eq!(charts.charts_of_host(&HOST, |_| stop()), Ok(false));
    assert_eq!(charts.dimensions_of_host(&HOST, |_| stop()), Ok(false));
    assert_eq!(charts.labels(&[0x11; 16], |_| stop()), Ok(false));
    assert_eq!(seen, 3);
}

#[test]
fn a_row_with_a_bad_uuid_is_left_out() {
    let (directory, writer) = directory();
    writer
        .execute_batch(
            "INSERT INTO chart (chart_id, host_id, type, id) VALUES
                 (x'1234', x'07070707070707070707070707070707', 'bad', 'length'),
                 (NULL, x'07070707070707070707070707070707', 'no', 'uuid'),
                 (5, x'07070707070707070707070707070707', 'a', 'number');
             INSERT INTO dimension (dim_id, chart_id, id) VALUES
                 ('short', x'22222222222222222222222222222222', 'bad');",
        )
        .unwrap();
    let charts = open(&directory);
    assert_eq!(
        ids(&charts),
        (Ok(true), vec!["disk.sda".into(), "system.cpu".into()])
    );
    let errors = ERRORS.take();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("2 charts of node 07070707-"));
    let mut seen = 0;
    let result = charts.dimensions_of_host(&HOST, |_| {
        seen += 1;
        true
    });
    assert_eq!((result, seen), (Ok(true), 3));
    assert!(ERRORS.take()[0].contains("1 dimensions of node 07070707-"));
}

#[test]
fn a_damaged_file_is_marked_for_the_next_start() {
    let (directory, writer) = directory();
    drop(writer);
    let path = directory.path().join("netdata-meta.db");
    let marks = |names: [&str; 2]| names.map(|name| directory.path().join(name).exists());
    let marks = || marks([".netdata-meta.db.recover", ".netdata-meta.db.delete"]);

    // a disk fails while the Agent runs
    let charts = open(&directory);
    let mut damaged = fs::read(&path).unwrap();
    // all but the schema
    damaged[4096..].fill(0xff);
    fs::write(&path, damaged).unwrap();
    assert_eq!(ids(&charts).0, Err(Failure::Damaged));
    assert_eq!(marks(), [true, false]);
    let errors = ERRORS.take();
    assert!(
        errors
            .last()
            .unwrap()
            .ends_with("The next start of the Agent repairs it.")
    );
}

#[test]
fn nothing_is_read_after_the_end() {
    let (directory, _writer) = directory();
    let charts = open(&directory);
    assert_eq!(ids(&charts).1.len(), 2);
    charts.close();
    assert_eq!(ids(&charts), (Err(Failure::Closed), vec![]));
    assert_eq!(ERRORS.take(), [""; 0]);
}
