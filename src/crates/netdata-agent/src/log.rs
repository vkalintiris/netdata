// SPDX-License-Identifier: GPL-3.0-or-later
//! The logs of the Agent.
//!
//! ```no_run
//! use netdata_agent::log::{self, Field, Journal, Name, Priority};
//!
//! fn say_that_a_disk_is_full(host: &[u8]) {
//!     log::line(Journal::Daemon, Priority::Warning, b"a disk is full");
//!     let fields = [Field::text(Name::NidlNode, host)];
//!     log::record(Journal::Health, Priority::Warning, b"a disk is full", &fields);
//! }
//! ```
use crate::sys::{Bytes, log as sys};
use std::{marker::PhantomData, ptr};

pub use sys::{Journal, LogField as Name, Priority};

/// A field of a line, for who searches the log.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct Field<'a>(sys::LogEntry, PhantomData<&'a [u8]>);

impl<'a> Field<'a> {
    const fn empty(field: Name, value: sys::LogValue) -> sys::LogEntry {
        sys::LogEntry {
            field,
            value,
            text: Bytes::of(&[]),
            unsigned_number: 0,
            signed_number: 0,
            real: 0.0,
        }
    }

    /// The line does not have it if the text is empty.
    pub const fn text(name: Name, text: &'a [u8]) -> Self {
        let mut entry = Self::empty(name, sys::LogValue::Text);
        entry.text = Bytes::of(text);
        Self(entry, PhantomData)
    }

    /// The line does not have it if all bytes are 0.
    pub const fn uuid(name: Name, uuid: &'a [u8; 16]) -> Self {
        let mut entry = Self::empty(name, sys::LogValue::Uuid);
        entry.text = Bytes::of(uuid);
        Self(entry, PhantomData)
    }

    /// A number from 0 on.
    pub const fn unsigned(name: Name, number: u64) -> Self {
        let mut entry = Self::empty(name, sys::LogValue::Unsigned);
        entry.unsigned_number = number;
        Self(entry, PhantomData)
    }

    /// Any whole number.
    pub const fn signed(name: Name, number: i64) -> Self {
        let mut entry = Self::empty(name, sys::LogValue::Signed);
        entry.signed_number = number;
        Self(entry, PhantomData)
    }

    /// Any other number.
    pub const fn real(name: Name, number: f64) -> Self {
        let mut entry = Self::empty(name, sys::LogValue::Real);
        entry.real = number;
        Self(entry, PhantomData)
    }
}

/// Writes a line. If the last call of this thread to the system failed, the line says that too.
pub fn line(journal: Journal, priority: Priority, text: &[u8]) {
    // SAFETY: the text is valid for the call, and there are no fields.
    unsafe { sys::nd_agent_log(journal, priority, Bytes::of(text), ptr::null(), 0) }
}

/// Writes a line with at most 32 fields.
pub fn record(journal: Journal, priority: Priority, text: &[u8], fields: &[Field<'_>]) {
    assert!(
        fields.len() <= 32,
        "a line of the log has 32 fields at most"
    );
    let entries = fields.as_ptr().cast();
    // SAFETY: the texts are valid for the call, and `Field` is a `LogEntry`.
    unsafe { sys::nd_agent_log(journal, priority, Bytes::of(text), entries, fields.len()) }
}
