// SPDX-License-Identifier: GPL-3.0-or-later
//! Other systems have no unified log. The crate compiles there, so that its tests can run.

use crate::log_store::{Entry, LogStore, Order, Reader, Record, Snapshot};

pub struct SystemLog;

impl SystemLog {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self
    }
}

/// There is none.
pub enum NoLog {}

impl LogStore for SystemLog {
    type Snapshot = NoLog;

    fn open(&self) -> Result<NoLog, String> {
        Err("this system has no unified log".to_owned())
    }
}

impl Snapshot for NoLog {
    type Record = NoLog;
    type Reader = NoLog;

    fn read(&self, _: &Order<'_>) -> Result<NoLog, String> {
        match *self {}
    }
}

impl Reader for NoLog {
    type Record = NoLog;

    fn next(&mut self) -> Result<Option<NoLog>, String> {
        match *self {}
    }
}

impl Record for NoLog {
    fn time_usec(&self) -> u64 {
        match *self {}
    }
    fn describe(&self, _: bool, _: &mut Entry) -> Result<(), String> {
        match *self {}
    }
}
