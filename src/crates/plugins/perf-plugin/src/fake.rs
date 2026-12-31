// SPDX-License-Identifier: GPL-3.0-or-later
//! A kernel for tests: counters that give the readings a test chose, and refuse as it chose.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::rc::Rc;

use crate::events::Spec;
use crate::kernel::{Counter, Kernel, Reading};

/// A fake counter is named by its `config` and processor.
pub type Name = (u64, u32);

/// What happened to the fake counters.
#[derive(Default)]
pub struct Log {
    /// The counter opened and its leader, if it joined one.
    pub opened: Vec<(Name, Option<Name>)>,
    pub closed: Vec<Name>,
    pub restarted: Vec<Name>,
}

#[derive(Default)]
pub struct Fake {
    pub log: Rc<RefCell<Log>>,
    /// Error numbers that opening gives, by counter and by whether it would join a group.
    pub refused: Vec<(Name, bool, i32)>,
    pub readings: BTreeMap<Name, VecDeque<Option<Reading>>>,
}

pub struct FakeCounter {
    name: Name,
    log: Rc<RefCell<Log>>,
    readings: VecDeque<Option<Reading>>,
}

impl Kernel for Fake {
    type Counter = FakeCounter;

    fn open(
        &mut self,
        spec: Spec,
        cpu: u32,
        leader: Option<&FakeCounter>,
    ) -> io::Result<FakeCounter> {
        let name = (spec.config, cpu);
        let grouped = leader.is_some();
        if let Some(&(_, _, number)) = self
            .refused
            .iter()
            .find(|(n, g, _)| *n == name && *g == grouped)
        {
            return Err(io::Error::from_raw_os_error(number));
        }
        self.log
            .borrow_mut()
            .opened
            .push((name, leader.map(|leader| leader.name)));
        Ok(FakeCounter {
            name,
            log: self.log.clone(),
            readings: self.readings.get(&name).cloned().unwrap_or_default(),
        })
    }
}

impl Counter for FakeCounter {
    fn read(&mut self) -> io::Result<Reading> {
        self.readings
            .pop_front()
            .flatten()
            .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    fn restart_group(&self) -> io::Result<()> {
        self.log.borrow_mut().restarted.push(self.name);
        Ok(())
    }
}

impl Drop for FakeCounter {
    fn drop(&mut self) {
        self.log.borrow_mut().closed.push(self.name);
    }
}

pub fn reading(value: u64, time_enabled: u64, time_running: u64) -> Reading {
    Reading {
        value,
        time_enabled,
        time_running,
    }
}
