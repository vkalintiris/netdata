// SPDX-License-Identifier: GPL-3.0-or-later
//! The shares, with queries that the test answers.

use std::{cell::RefCell, collections::VecDeque, path::Path, rc::Rc};

use super::*;
use crate::modules::windows::Collector;
use crate::modules::windows::{Rig, windows_module};

/// Never started: the rig gets a module with queries of its own.
struct Never;

impl Collector for Never {
    fn start(_: &Env) -> Result<Box<dyn Module>, Failure> {
        Err(Failure::disable("only in the test"))
    }
}

/// What the next reads give; None is a query that cannot be opened.
#[derive(Default)]
struct Machine {
    reads: VecDeque<io::Result<Rows>>,
    closed: bool,
    opened: u32,
}

struct Fake(Rc<RefCell<Machine>>);

impl Query for Fake {
    fn read(&mut self) -> io::Result<Rows> {
        let next = self.0.borrow_mut().reads.pop_front();
        next.unwrap_or_else(|| Ok(Rows::new()))
    }
}

fn rig(machine: &Rc<RefCell<Machine>>) -> Rig {
    let machine = machine.clone();
    let open: Open = Box::new(move || {
        let mut state = machine.borrow_mut();
        if state.closed {
            return Err(io::Error::other("no such object"));
        }
        state.opened += 1;
        Ok(Box::new(Fake(machine.clone())) as Box<dyn Query>)
    });
    Rig::start_with(
        &windows_module::<Never>("PerflibSMB"),
        Path::new(""),
        [],
        |env| Ok(Box::new(Smb::new(env, open))),
    )
    .unwrap()
}

fn rows(shares: &[(&str, [Option<u64>; 8])]) -> io::Result<Rows> {
    let row = |(name, values): &(&str, [Option<u64>; 8])| (name.to_string(), values.to_vec());
    Ok(shares.iter().map(row).collect())
}

const ALL_EIGHT: [Option<u64>; 8] = [
    Some(1),
    Some(2),
    Some(3),
    Some(4),
    Some(5),
    Some(6),
    Some(7),
    Some(8),
];

#[test]
fn each_counter_makes_its_dimension_and_the_total_has_no_charts() {
    let machine = Rc::new(RefCell::new(Machine::default()));
    let mut rig = rig(&machine);
    let reads = rows(&[(r"\\*\C$", ALL_EIGHT), ("_Total", ALL_EIGHT)]);
    machine.borrow_mut().reads.push_back(reads);
    rig.collect().unwrap();

    assert_eq!(rig.recorder.live().len(), 7);
    let expected = [
        ("current_open_file_count", "open", 1),
        ("write_requests", "writes", 2),
        ("read_requests", "reads", 3),
        ("metadata_requests", "metadata", 4),
        ("files_opened", "opened", 5),
        ("tree_connects", "connects", 6),
        ("traffic", "received", 7),
        ("traffic", "sent", 8),
    ];
    for (suffix, dimension, value) in expected {
        // as C writes the ids
        let id = format!("smb.smb_share_//_/C__{suffix}");
        let chart = rig.recorder.chart(&id);
        let chart = chart.unwrap_or_else(|| panic!("{id}: {:?}", rig.recorder.live()));
        assert_eq!(chart.value(dimension), Some(value), "{id}");
        assert_eq!(chart.context, format!("smb.server_shares_{suffix}"));
        assert_eq!(chart.family, "shares");
    }
}

#[test]
fn shares_come_and_go_and_an_error_ends_none() {
    let machine = Rc::new(RefCell::new(Machine::default()));
    let mut rig = rig(&machine);
    let mut partial = ALL_EIGHT;
    partial[7] = None;
    let push = |read| machine.borrow_mut().reads.push_back(read);

    push(rows(&[("a", partial), ("b", ALL_EIGHT)]));
    rig.collect().unwrap();
    assert_eq!(rig.recorder.live().len(), 14);

    push(Err(io::Error::other("failed")));
    assert!(rig.after(1).is_err());
    assert_eq!(rig.recorder.live().len(), 14);

    push(rows(&[("b", ALL_EIGHT)]));
    rig.after(1).unwrap();
    assert_eq!(rig.recorder.live().len(), 7);

    // no share is left
    push(rows(&[]));
    rig.after(1).unwrap();
    assert!(rig.recorder.live().is_empty());
}

#[test]
fn a_query_is_opened_again_when_it_is_of_no_use() {
    let machine = Rc::new(RefCell::new(Machine {
        closed: true,
        ..Machine::default()
    }));
    let mut rig = rig(&machine);
    rig.collect().unwrap();
    machine.borrow_mut().closed = false;
    // not before a minute
    rig.after(59).unwrap();
    assert_eq!(machine.borrow().opened, 0);
    rig.after(1).unwrap();
    assert_eq!(machine.borrow().opened, 1);

    for _ in 0..FAILURES {
        let failed = Err(io::Error::other("failed"));
        machine.borrow_mut().reads.push_back(failed);
        assert!(rig.after(1).is_err());
    }
    rig.after(1).unwrap();
    assert_eq!(machine.borrow().opened, 2);

    // one counter gives nothing for any share
    let mut partial = ALL_EIGHT;
    partial[0] = None;
    for _ in 0..2 {
        machine
            .borrow_mut()
            .reads
            .push_back(rows(&[("a", partial)]));
        rig.after(30).unwrap();
    }
    rig.after(1).unwrap();
    assert_eq!(machine.borrow().opened, 3);
}
