// SPDX-License-Identifier: GPL-3.0-or-later
//! Queries as their callers ask them: metrics in, a table or one value out.

/// The same answers as the C daemon.
mod answers_of_c;
/// The metrics that the C daemon was asked about.
mod fixture;
/// What stops a query, what it may cost, and requests and storage that make no sense.
mod limits;
/// Queries with threads of their own.
mod threads;
/// Rules for values that the answers of C do not show.
mod values;

use nd_query::{GroupBy, Options, Pass, Request, Table};

use fixture::BASE;

/// A clock long after the samples.
const NOW: i64 = 1_800_000_000;

/// The whole time of the fixture in so many rows.
fn request(points: usize) -> Request {
    Request::new(BASE, BASE + 1200, points, NOW)
}

fn grouped(by: GroupBy) -> Request {
    let first = Pass {
        by,
        ..Pass::default()
    };
    Request {
        group_by: Some([first, Pass::default()]),
        options: Options::VIRTUAL_POINTS,
        ..request(20)
    }
}

fn same(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

#[track_caller]
fn assert_same(a: &Table, b: &Table) {
    assert_eq!(a.rows, b.rows);
    assert_eq!(a.columns.len(), b.columns.len());
    for column in 0..a.columns.len() {
        assert_eq!(a.columns[column].id, b.columns[column].id);
        assert_eq!(a.columns[column].flags, b.columns[column].flags);
        for row in 0..a.rows {
            assert!(same(a.value(row, column), b.value(row, column)));
            assert!(same(
                a.anomaly_rate(row, column),
                b.anomaly_rate(row, column)
            ));
            assert_eq!(a.flags(row, column), b.flags(row, column));
        }
    }
    assert_eq!(a.points_read, b.points_read);
    assert_eq!(a.db, b.db);
    assert_eq!(a.summary.instances.len(), b.summary.instances.len());
}
