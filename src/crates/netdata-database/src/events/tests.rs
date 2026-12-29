// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::{settings, turns::Turns};
use rusqlite::Connection;
use tempfile::TempDir;

const NOW_S: i64 = 1_700_000_000;

fn open(directory: &TempDir) -> Meta {
    settings::set_usual();
    let turns = Box::leak(Box::<Turns>::default());
    Meta::open(Some(directory.path()), turns).unwrap()
}

fn add(meta: &Meta, event: AgentEvent, values: &[i64]) {
    for value in values {
        assert_eq!(meta.add_agent_event(event, b"v2", *value, NOW_S), Ok(()));
    }
}

/// Type, version, value and time of the rows.
fn rows(directory: &TempDir) -> Vec<(i64, String, i64, i64)> {
    let file = Connection::open(directory.path().join("netdata-meta.db")).unwrap();
    let sql = "SELECT event_type, version, value, date_created FROM agent_event_log ORDER BY id";
    let mut statement = file.prepare(sql).unwrap();
    let rows = statement.query_map([], |row| row.try_into()).unwrap();
    rows.map(Result::unwrap).collect()
}

#[test]
fn an_event_is_stored_as_c_did() {
    let directory = TempDir::new().unwrap();
    let meta = open(&directory);
    add(&meta, AgentEvent::Start, &[5]);
    add(&meta, AgentEvent::End, &[1 << 40]);
    let expected = [(1, "v2".into(), 5, NOW_S), (2, "v2".into(), 1 << 40, NOW_S)];
    assert_eq!(rows(&directory), expected);
}

#[test]
fn events_of_more_than_30_days_go() {
    let directory = TempDir::new().unwrap();
    let meta = open(&directory);
    add(&meta, AgentEvent::Start, &[1]);
    let days_30 = NOW_S + 30 * 86_400;
    assert_eq!(meta.clean_agent_events(days_30), Ok(()));
    assert_eq!(rows(&directory).len(), 1);
    assert_eq!(meta.clean_agent_events(days_30 + 1), Ok(()));
    assert_eq!(rows(&directory).len(), 0);
}

#[test]
fn the_median_is_the_middle_one_or_the_whole_part_between_two() {
    for (values, median) in [
        ([].as_slice(), 0),
        (&[7], 7),
        (&[9, 1, 100], 9),
        (&[1000, 4, 1, 7], 5),
        (&[3, 1 << 40], (1 << 39) + 1),
    ] {
        let directory = TempDir::new().unwrap();
        let meta = open(&directory);
        add(&meta, AgentEvent::Start, values);
        add(&meta, AgentEvent::End, &[50]);
        assert_eq!(meta.median_of_agent_event(AgentEvent::Start), median);
        assert_eq!(meta.median_of_agent_event(AgentEvent::End), 50);
    }
}

#[test]
fn a_median_is_read_once() {
    let directory = TempDir::new().unwrap();
    let meta = open(&directory);
    add(&meta, AgentEvent::Start, &[7]);
    assert_eq!(meta.median_of_agent_event(AgentEvent::Start), 7);
    add(&meta, AgentEvent::Start, &[1000, 1000]);
    assert_eq!(meta.median_of_agent_event(AgentEvent::Start), 7);
    meta.close();
    assert_eq!(meta.median_of_agent_event(AgentEvent::Start), 7);
    // the first question fails, and nobody asks the disk again
    assert_eq!(meta.median_of_agent_event(AgentEvent::End), 0);
}
