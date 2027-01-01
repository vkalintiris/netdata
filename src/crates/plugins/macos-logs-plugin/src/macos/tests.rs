// SPDX-License-Identifier: GPL-3.0-or-later
//! The store of this Mac. What needs no rights reads the log of the own process. The others are ignored: they need a user of
//! the group `admin`, or root, and an hour of log.

use std::{
    ffi::{CString, c_int},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use logs_query::{Control, Filter};
use objc2::AnyThread;
use serde_json::{Value, json};

use super::*;
use crate::{
    MacosLogs,
    predicate::{Condition, conditions},
    row::Row,
    steps::Span,
};

const SECOND: u64 = 1_000_000;

unsafe extern "C" {
    fn syslog(priority: c_int, format: *const c_char, ...);
    fn proc_pidinfo(pid: c_int, kind: c_int, argument: u64, info: *mut i32, size: c_int) -> c_int;
    fn proc_pid_rusage(pid: c_int, version: c_int, usage: *mut u64) -> c_int;
}

/// Writes an entry of the level Notice, which is what the system makes of LOG_NOTICE.
fn write_notice(text: &str) {
    let text = CString::new(text).unwrap();
    // SAFETY: the format takes one string that ends with a zero. 5 is LOG_NOTICE.
    unsafe { syslog(5, c"%s".as_ptr(), text.as_ptr()) }
}

fn now_usec() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_micros() as u64
}

fn read_all(
    log: &SystemLog,
    span: Span,
    direction: Direction,
    conditions: &[Condition],
) -> Result<Vec<LogEntry>, String> {
    let order = Order {
        span,
        direction,
        conditions,
    };
    let mut reader = log.open()?.read(&order)?;
    let mut entries = Vec::new();
    while let Some(entry) = reader.next()? {
        let time = entry.time_usec();
        let is_beyond = match direction {
            Direction::Forward => time > span.before,
            Direction::Backward => time < span.after,
        };
        if is_beyond {
            break;
        }
        if (span.after..=span.before).contains(&time) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

fn described(entry: &LogEntry) -> Entry {
    let mut values = Entry::default();
    entry.describe(true, &mut values).unwrap();
    values
}

#[test]
fn a_process_reads_what_it_wrote() {
    let log = SystemLog::of_this_process();
    let is_ours = |entry: &Entry| entry.message.starts_with("macos-logs test ");
    let after = now_usec() - SECOND;
    for number in 0..50 {
        write_notice(&format!("macos-logs test {number}"));
    }
    // the log is written by another process
    let limit = Instant::now() + Duration::from_secs(20);
    let (span, forward) = loop {
        let span = Span {
            after,
            before: now_usec() + SECOND,
        };
        let entries = read_all(&log, span, Direction::Forward, &[]).unwrap();
        let ours = entries.iter().filter(|one| is_ours(&described(one)));
        if ours.count() >= 50 {
            break (span, entries);
        }
        assert!(Instant::now() < limit, "{} entries", entries.len());
        std::thread::sleep(Duration::from_millis(200));
    };
    let program = std::env::current_exe().unwrap();
    let program = program.file_name().unwrap().to_str().unwrap();
    // one thread wrote them; what other threads of this process write meanwhile may be out of order
    let ours = forward.iter().filter(|one| is_ours(&described(one)));
    assert!(ours.is_sorted_by_key(|one| one.time_usec()));
    for entry in forward.iter().map(described).filter(is_ours) {
        assert_eq!((entry.kind, entry.level), (Kind::Log, 3));
        assert_eq!(entry.pid, std::process::id() as i32);
        assert_eq!(entry.process, program);
        assert!(!entry.sender.is_empty() && entry.thread != 0);
        assert_eq!(entry.format, "%s");
    }

    let backward = read_all(&log, span, Direction::Backward, &[]).unwrap();
    // this store does not know the other direction, so the order is not checked
    assert!(backward.len() >= forward.len());

    let notices = conditions(&[
        Filter::new("LEVEL", ["Notice", "Fault"]),
        Filter::new("PROCESS", [program]),
    ]);
    let found = read_all(&log, span, Direction::Forward, &notices).unwrap();
    assert!(found.len() >= 50);
    assert!(
        found
            .iter()
            .all(|one| [3, 5].contains(&described(one).level))
    );
    let errors = conditions(&[Filter::new("LEVEL", ["Error"])]);
    let found = read_all(&log, span, Direction::Forward, &errors).unwrap();
    assert!(!found.iter().map(described).any(|one| is_ours(&one)));
    let nothing = conditions(&[Filter::new("PROCESS", ["nobody"])]);
    for direction in [Direction::Forward, Direction::Backward] {
        let found = read_all(&log, span, direction, &nothing).unwrap();
        assert_eq!(found.len(), 0);
    }
}

#[test]
fn what_the_store_refuses_is_an_error() {
    let refused = [Condition {
        key: "level",
        values: vec![KeyValue::Number(1)],
    }];
    let span = Span {
        after: now_usec() - SECOND,
        before: now_usec(),
    };
    let log = SystemLog::of_this_process();
    let found = read_all(&log, span, Direction::Forward, &refused);
    assert!(found.is_err());
}

#[test]
fn an_exception_is_an_error() {
    let result = guarded(|| {
        let format = NSString::from_str("this is ( no predicate");
        // SAFETY: the format is wrong, which is an exception and nothing worse.
        let predicate = unsafe { NSPredicate::predicateWithFormat_argumentArray(&format, None) };
        Ok(predicate)
    });
    assert!(result.unwrap_err().starts_with("exception: "));
}

#[test]
fn text_that_is_no_unicode_is_shown_as_far_as_possible() {
    let mut units: Vec<u16> = "ab".encode_utf16().collect();
    units.insert(1, 0xd800);
    // SAFETY: the pointer and the length are of the same array, which the string copies.
    let text = unsafe {
        NSString::initWithCharacters_length(
            NSString::alloc(),
            std::ptr::NonNull::new(units.as_mut_ptr()).unwrap(),
            units.len(),
        )
    };
    let mut copy = "old".to_owned();
    copy_text(Some(&text), &mut copy);
    assert_eq!(copy, "a\u{fffd}b");
    copy_text(Some(&NSString::from_str("größer")), &mut copy);
    assert_eq!(copy, "größer");
    copy_text(None, &mut copy);
    assert_eq!(copy, "");
}

/// A few seconds of ten minutes ago, which are written and do not change any more.
fn closed_window(seconds: u64) -> Span {
    let before = now_usec() - 600 * SECOND;
    Span {
        after: before - seconds * SECOND,
        before,
    }
}

/// The entries of `span` that meet `conditions`, and how many of them have `value` in `field`.
fn count(log: &SystemLog, span: Span, of: &[Condition], field: usize, value: &[u8]) -> usize {
    let found = read_all(log, span, Direction::Forward, of).unwrap();
    let has_value = found.iter().filter(|one| {
        let mut row = Row::default();
        row.fill(&described(one));
        row.values()
            .iter()
            .any(|(id, one)| id.0 == field && *one == value)
    });
    has_value.count()
}

/// For each key of the table: the store finds the same entries as we do.
#[test]
#[ignore = "reads the log of the system"]
fn the_store_filters_as_we_do() {
    let log = SystemLog::new();
    let span = closed_window(20);
    let all = read_all(&log, span, Direction::Forward, &[]).unwrap();
    println!("{} entries", all.len());
    for (field, column) in crate::columns::FIELDS.iter().enumerate() {
        // the values of this field, the most frequent and the rarest first
        let mut counts = std::collections::BTreeMap::<Vec<u8>, usize>::new();
        for one in &all {
            let mut row = Row::default();
            row.fill(&described(one));
            for (_, value) in row.values().iter().filter(|(id, _)| id.0 == field) {
                *counts.entry(value.to_vec()).or_default() += 1;
            }
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        counts.sort_by_key(|(_, count)| *count);
        let last = counts.len().saturating_sub(4);
        for (index, (value, first)) in counts.iter().enumerate() {
            if index >= 4 && index < last {
                continue;
            }
            let conditions = conditions(&[Filter::new(column.name, [value.as_slice()])]);
            if conditions.is_empty() {
                continue;
            }
            let by_store = count(&log, span, &conditions, field, value);
            // only numbers: the log is private
            println!(
                "{} #{index}: {first} here, {by_store} from the store",
                column.name
            );
            // macOS removes old entries at any time: what the store does not find must be gone for us too
            assert!(by_store <= *first, "{}", column.name);
            if by_store < *first {
                let left = count(&log, span, &[], field, value);
                assert!(left <= by_store, "{}: {left} are left", column.name);
            }
        }
    }
}

fn threads() -> i32 {
    // `struct proc_taskinfo`: six numbers of 64 bits, then twelve of 32
    let mut info = [0_i32; 24];
    // SAFETY: the memory has the size that is given. 4 is PROC_PIDTASKINFO.
    let size = unsafe { proc_pidinfo(std::process::id() as i32, 4, 0, info.as_mut_ptr(), 96) };
    assert_eq!(size, 96);
    info[21]
}

/// The system has 64 threads for this. With each reading that ends early one would be lost.
#[test]
#[ignore = "reads the log of the system"]
fn readings_that_end_early_leave_no_thread() {
    let log = SystemLog::new();
    let span = closed_window(1);
    for direction in [Direction::Forward, Direction::Backward] {
        for entries in [0, 1, 500] {
            for _ in 0..12 {
                let order = Order {
                    span,
                    direction,
                    conditions: &[],
                };
                let mut reader = log.open().unwrap().read(&order).unwrap();
                let mut last = None;
                for _ in 0..entries {
                    last = reader.next().unwrap();
                }
                drop(reader);
                // an entry is whole without its reader
                let message = last.map(|one| described(&one).process);
                assert!(message.is_none_or(|process| !process.is_empty()));
            }
            println!(
                "{entries} {direction:?}: {} threads, {}",
                threads(),
                memory()
            );
        }
    }
    std::thread::sleep(Duration::from_secs(1));
    assert!(threads() < 16, "{} threads", threads());
}

#[test]
#[ignore = "reads the log of the system"]
fn print_the_memory_that_many_entries_take() {
    let log = SystemLog::new();
    let order = Order {
        span: closed_window(0),
        direction: Direction::Forward,
        conditions: &[],
    };
    let mut reader = log.open().unwrap().read(&order).unwrap();
    let mut entry = Entry::default();
    let (mut count, mut disorder) = (0, 0);
    let mut newest = 0_u64;
    while let Some(record) = reader.next().unwrap() {
        record.describe(true, &mut entry).unwrap();
        let time = record.time_usec();
        disorder = disorder.max(newest.saturating_sub(time));
        newest = newest.max(time);
        count += 1;
        if count % 100_000 == 0 {
            println!("{count} entries, {}", memory());
        }
        if count == 600_000 {
            break;
        }
    }
    println!("{count} entries, out of order by at most {disorder} us");
    println!("before: {}", memory());
    let mut held = Vec::new();
    while let Some(record) = reader.next().unwrap() {
        held.push(record);
        if held.len() == crate::steps::MOST_ENTRIES {
            break;
        }
    }
    println!("{} held entries: {}", held.len(), memory());
}

/// The memory of this process that is not a mapped file, now and at most. The system maps the files of the log.
fn memory() -> String {
    // `struct rusage_info_v4`
    let mut usage = [0_u64; 64];
    // SAFETY: the memory is larger than the structure of version 4.
    let result = unsafe { proc_pid_rusage(std::process::id() as i32, 4, usage.as_mut_ptr()) };
    assert_eq!(result, 0);
    let kib = |index: usize| usage[index] / 1024;
    format!(
        "{} KiB, at most {} KiB, with files {} KiB",
        kib(9),
        kib(30),
        kib(8)
    )
}

#[test]
#[ignore = "reads the log of the system"]
fn queries_of_the_past_and_of_now_are_quick() {
    let logs = MacosLogs::new(SystemLog::new());
    let ask = |what: &str, mut request: Value, ago: u64, seconds: u64, timeout: u64| {
        let before = now_usec() / SECOND - ago;
        request["after"] = (before - seconds).into();
        request["before"] = before.into();
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout);
        let at_deadline = || deadline;
        let mut ignore = |_, _| {};
        let mut control = Control::new(&at_deadline, &|| false, &mut ignore);
        let response = logs.answer(&[], Some(request.to_string().as_bytes()), &mut control);
        let took = started.elapsed();
        let answer: Value = serde_json::from_slice(&response.body).unwrap();
        println!(
            "{what}: {} ms, status {}, partial {}, read {}, matched {}, page {}, {}",
            took.as_millis(),
            response.status,
            answer["partial"],
            answer["_stats"]["rows_examined"],
            answer["items"]["matched"],
            answer["data"].as_array().map_or(0, Vec::len),
            memory()
        );
        assert_eq!(response.status, 200);
        took
    };
    const DAY: u64 = 86_400;
    ask("first", json!({"last": 5}), 0, 2, 20);
    ask("now, 30 s", json!({}), 0, 30, 20);
    let past = ask("yesterday, 30 s", json!({}), DAY, 30, 20);
    assert!(past < Duration::from_secs(5));
    ask(
        "yesterday, 30 s, forward",
        json!({"direction": "forward"}),
        DAY,
        30,
        20,
    );
    ask(
        "yesterday, a page",
        json!({"data_only": true}),
        DAY,
        3600,
        20,
    );
    let nobody = json!({"selections": {"SIGNPOST_NAME": ["nobody"]}});
    let nothing = ask("no match, yesterday, 60 s", nobody.clone(), DAY, 60, 5);
    assert!(nothing < Duration::from_secs(3));
    ask("no match, now, 60 s", nobody.clone(), 0, 60, 5);
    let limited = ask("no match, now, an hour, limit 3 s", nobody, 0, 3600, 3);
    assert!(limited < Duration::from_secs(5));
    let limited = ask(
        "all, two hours ago, an hour, limit 3 s",
        json!({}),
        7200,
        3600,
        3,
    );
    assert!(limited < Duration::from_secs(5));
    let launchd = json!({"selections": {"PROCESS": ["launchd"]}});
    ask("launchd, now, 300 s", launchd, 0, 300, 20);
    let errors = json!({"selections": {"LEVEL": ["Error"]}, "query": "fail*"});
    ask("errors with fail, now, 60 s", errors, 0, 60, 20);
}
