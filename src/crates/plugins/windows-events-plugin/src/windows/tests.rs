// SPDX-License-Identifier: GPL-3.0-or-later
//! Over the event log of the machine: every Windows has events in `System`.

use super::*;
use crate::xml;

fn read(log: &WindowsLog, xpath: &str, direction: Direction, most: usize) -> Vec<(Event, Handle)> {
    let mut reader = log.read("System", xpath, direction).unwrap();
    let mut events = Vec::new();
    while events.len() < most {
        let mut event = Event::default();
        match reader.next(&mut event) {
            Ok(Some(handle)) => events.push((event, handle)),
            Ok(None) => break,
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::TimedOut),
        }
    }
    events
}

#[test]
fn events_come_in_both_directions() {
    let log = open().unwrap();
    let oldest = read(&log, "*", Direction::Forward, 700);
    let newest = read(&log, "*", Direction::Backward, 700);
    assert!(oldest.is_sorted_by_key(|(event, _)| event.record));
    assert!(newest.is_sorted_by_key(|(event, _)| std::cmp::Reverse(event.record)));
    for (event, _) in oldest.iter().chain(&newest) {
        assert!(
            event.time_usec > 1_000_000_000_000_000,
            "{}",
            event.time_usec
        );
        assert_eq!(event.channel, "System");
        assert!(!event.provider.is_empty() && !event.computer.is_empty());
    }
}

#[test]
fn the_xpath_of_a_time_selects() {
    let log = open().unwrap();
    let newest = read(&log, "*", Direction::Backward, 30);
    let times: Vec<u64> = newest.iter().map(|(event, _)| event.time_usec).collect();
    let middle = times[times.len() / 2];
    let text = chrono::DateTime::from_timestamp_micros(middle.cast_signed()).unwrap();
    let text = text.format("%Y-%m-%dT%H:%M:%S%.3fZ");
    let xpath = format!("*[System[TimeCreated[@SystemTime>='{text}']]]");
    let found = read(&log, &xpath, Direction::Backward, 10_000);
    let expected = times.iter().filter(|time| **time >= middle).count();
    assert!(found.len() >= expected, "{} of {expected}", found.len());
    assert!(
        found
            .iter()
            .all(|(event, _)| event.time_usec + 1000 >= middle)
    );
    assert!(log.read("System", "*[", Direction::Backward).is_err());
}

#[test]
fn events_have_texts() {
    let log = open().unwrap();
    let mut messages = 0;
    for (event, handle) in read(&log, "*", Direction::Backward, 50) {
        let plain = log.xml(None, &handle).unwrap();
        assert!(plain.contains(&format!("<EventRecordID>{}</EventRecordID>", event.record)));
        if let Ok(publisher) = log.publisher(&event.provider) {
            let xml = log.xml(Some(&publisher), &handle).unwrap();
            assert!(xml.starts_with("<Event") && xml.ends_with("</Event>"));
            if let Ok(message) = log.message(&publisher, &handle) {
                assert_eq!(xml::rendered_message(&xml).unwrap_or_default(), message);
                messages += usize::from(!message.is_empty());
            }
        }
    }
    assert_ne!(messages, 0);
}

#[test]
fn channels_and_publishers_are_described() {
    let log = open().unwrap();
    assert!(log.channels().unwrap().iter().any(|name| name == "System"));
    let config = log.config("System").unwrap();
    assert!(config.is_classic && config.is_enabled);
    assert_eq!(config.channel_type, ChannelType::Admin);
    let size = log.size("System").unwrap();
    assert!(size.bytes > 0 && size.events > 0);

    let publisher = log.publisher("Microsoft-Windows-Kernel-General").unwrap();
    let names = log.names(&publisher);
    assert!(names.has_files);
    assert!(!names.tasks.is_empty() && !names.keywords.is_empty());
    assert!(log.publisher("no such publisher").is_err());
    assert!(
        log.read("no such channel", "*", Direction::Forward)
            .is_err()
    );
}

#[test]
fn a_reader_goes_to_any_position() {
    let log = open().unwrap();
    let events = read(&log, "*", Direction::Forward, 40);
    let mut reader = log.read("System", "*", Direction::Forward).unwrap();
    let mut event = Event::default();
    for position in [30, 3, 0] {
        assert!(reader.go_to(position).unwrap());
        for (expected, _) in events.iter().skip(position as usize).take(5) {
            while let Err(error) = reader.next(&mut event) {
                assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            }
            assert_eq!(event.record, expected.record);
        }
    }
    assert!(!reader.go_to(1 << 40).unwrap());
}
