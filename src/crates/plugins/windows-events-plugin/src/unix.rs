// SPDX-License-Identifier: GPL-3.0-or-later
//! Other systems have no such event log. The program compiles there, so that its tests can run.

use std::io;

use logs_query::Direction;

use crate::event_log::{Account, ChannelConfig, Event, EventLog, NameKind, Names, Reader, Size};

/// There is none.
pub enum NoEventLog {}

pub fn open() -> io::Result<NoEventLog> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this system has no event log of Windows",
    ))
}

impl EventLog for NoEventLog {
    type Handle = NoEventLog;
    type Publisher = NoEventLog;
    type Reader = NoEventLog;

    fn channels(&self) -> io::Result<Vec<String>> {
        match *self {}
    }
    fn config(&self, _: &str) -> io::Result<ChannelConfig> {
        match *self {}
    }
    fn size(&self, _: &str) -> io::Result<Size> {
        match *self {}
    }
    fn read(&self, _: &str, _: &str, _: Direction) -> io::Result<NoEventLog> {
        match *self {}
    }
    fn publisher(&self, _: &str) -> io::Result<NoEventLog> {
        match *self {}
    }
    fn names(&self, _: &NoEventLog) -> Names {
        match *self {}
    }
    fn name(&self, _: Option<&NoEventLog>, _: &NoEventLog, _: NameKind) -> Option<String> {
        match *self {}
    }
    fn xml(&self, _: Option<&NoEventLog>, _: &NoEventLog) -> io::Result<String> {
        match *self {}
    }
    fn message(&self, _: Option<&NoEventLog>, _: &NoEventLog) -> io::Result<String> {
        match *self {}
    }
    fn sid_text(&self, _: &[u8]) -> Option<String> {
        match *self {}
    }
    fn account(&self, _: &[u8]) -> Option<Account> {
        match *self {}
    }
}

impl Reader for NoEventLog {
    type Handle = NoEventLog;

    fn go_to(&mut self, _: u64) -> io::Result<bool> {
        match *self {}
    }
    fn next(&mut self, _: &mut Event) -> io::Result<Option<NoEventLog>> {
        match *self {}
    }
}
