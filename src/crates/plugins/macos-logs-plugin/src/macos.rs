// SPDX-License-Identifier: GPL-3.0-or-later
//! The unified log of this Mac, through the framework OSLog.
//!
//! - **Exceptions.** One of Objective-C that gets into Rust ends the program. So every call goes through [`guarded`].
//! - **Memory.** The framework leaves objects to the pool of the thread, several for each entry. [`guarded`] has a pool of
//!   its own, so they are gone after each call. What is kept is retained, and released when it is dropped.
//! - **Threads.** [`Enumerator`] frees the thread that the framework forgets.
//! - **Missing values.** The headers promise objects where entries have none: an entry without a subsystem gives nil. So
//!   those are asked for here, and not by the methods of `objc2-os-log`, which panic then.
#![allow(unsafe_code)]

use std::{
    ffi::{CStr, c_char},
    panic::AssertUnwindSafe,
};

use logs_query::Direction;
use objc2::{
    Message,
    exception::catch,
    msg_send,
    rc::{Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_foundation::{NSArray, NSDate, NSError, NSNumber, NSPredicate, NSString};
use objc2_os_log::{
    OSLogEntry, OSLogEntryActivity, OSLogEntryBoundary, OSLogEntryFromProcess, OSLogEntryLog,
    OSLogEntrySignpost, OSLogEntryWithPayload, OSLogEnumeratorOptions, OSLogStore, OSLogStoreScope,
};

mod kept;

use kept::{Enumerator, Kept, LostThreads};

use crate::{
    log_store::{Entry, Kind, LogStore, Order, Reader, Record, Snapshot},
    predicate::KeyValue,
};

/// Calls the framework. An exception becomes an error.
fn guarded<R>(call: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    autoreleasepool(|_| {
        catch(AssertUnwindSafe(call)).unwrap_or_else(|exception| {
            Err(exception.map_or_else(
                || "an exception without an object".to_owned(),
                |exception| format!("exception: {exception}"),
            ))
        })
    })
}

fn error_text(error: &NSError) -> String {
    let mut text = String::new();
    copy_text(Some(&error.localizedDescription()), &mut text);
    format!("{text} ({} {})", error.domain(), error.code())
}

pub struct SystemLog {
    scope: OSLogStoreScope,
    lost: LostThreads,
}

impl SystemLog {
    /// The log of all programs. It needs root or the group `admin`.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            scope: OSLogStoreScope::System,
            lost: LostThreads::default(),
        }
    }

    /// What this process wrote, which needs no rights.
    #[cfg(test)]
    fn of_this_process() -> Self {
        Self {
            scope: OSLogStoreScope::CurrentProcessIdentifier,
            lost: LostThreads::default(),
        }
    }
}

impl LogStore for SystemLog {
    type Snapshot = Store;

    fn open(&self) -> Result<Store, String> {
        guarded(|| {
            // SAFETY: the scope is one of the constants of the framework.
            let store = unsafe { OSLogStore::storeWithScope_error(self.scope) };
            store
                .map(|store| Store {
                    store: Kept::new(store),
                    lost: self.lost.clone(),
                })
                .map_err(|error| error_text(&error))
        })
    }

    fn is_worn_out(&self) -> bool {
        self.lost.are_many()
    }
}

/// An open store. It stays on the thread that opened it.
pub struct Store {
    store: Kept<OSLogStore>,
    lost: LostThreads,
}

impl Snapshot for Store {
    type Record = LogEntry;
    type Reader = Entries;

    fn check(&self) -> Result<(), String> {
        self.lost.check()
    }

    fn read(&self, order: &Order<'_>) -> Result<Entries, String> {
        guarded(|| {
            let (options, start) = match order.direction {
                Direction::Forward => (OSLogEnumeratorOptions::empty(), order.span.after),
                Direction::Backward => (OSLogEnumeratorOptions::Reverse, order.span.before),
            };
            let predicate = predicate(order);
            // SAFETY: the store is open, and the position is of this store.
            let entries = unsafe {
                let position = self.store.positionWithDate(&date(start));
                self.store
                    .entriesEnumeratorWithOptions_position_predicate_error(
                        options,
                        Some(&position),
                        predicate.as_deref(),
                    )
            };
            entries
                .map(|entries| Entries(Enumerator::new(entries, self.lost.clone())))
                .map_err(|error| error_text(&error))
        })
    }
}

fn date(usec: u64) -> Retained<NSDate> {
    NSDate::dateWithTimeIntervalSince1970(usec as f64 / 1e6)
}

/// The conditions, or a time beyond the span: with the first entry there the reading ends.
fn predicate(order: &Order<'_>) -> Option<Retained<NSPredicate>> {
    if order.conditions.is_empty() {
        return None;
    }
    let mut format = String::new();
    let mut arguments: Vec<Retained<AnyObject>> = Vec::new();
    for condition in order.conditions {
        let alternatives = vec![format!("{} == %@", condition.key); condition.values.len()];
        let separator = if format.is_empty() { "" } else { " AND " };
        format.push_str(&format!("{separator}({})", alternatives.join(" OR ")));
        // the values are never part of the format
        arguments.extend(condition.values.iter().map(|value| match value {
            KeyValue::Text(text) => NSString::from_str(text).into_super().into_super(),
            KeyValue::Number(number) => {
                let number = NSNumber::new_i64(*number);
                number.into_super().into_super().into_super()
            }
        }));
    }
    let (beyond, end) = match order.direction {
        Direction::Forward => ("date > %@", order.span.before),
        Direction::Backward => ("date < %@", order.span.after),
    };
    arguments.push(date(end).into_super().into_super());
    let format = NSString::from_str(&format!("({format}) OR {beyond}"));
    // SAFETY: the format has as many places as there are arguments, each for an object.
    Some(unsafe {
        NSPredicate::predicateWithFormat_argumentArray(
            &format,
            Some(&NSArray::from_retained_slice(&arguments)),
        )
    })
}

pub struct Entries(Enumerator);

impl Reader for Entries {
    type Record = LogEntry;

    fn next(&mut self) -> Result<Option<LogEntry>, String> {
        guarded(|| {
            let Some(object) = self.0.get().and_then(|entries| entries.nextObject()) else {
                self.0.is_at_end = true;
                return Ok(None);
            };
            let entry = object
                .downcast::<OSLogEntry>()
                .map_err(|_| "the store gave something that is no entry".to_owned())?;
            // SAFETY: the method has no arguments and gives a date or nil.
            let date: Option<Retained<NSDate>> = unsafe { msg_send![&*entry, date] };
            let seconds = date.map_or(0.0, |date| date.timeIntervalSince1970());
            Ok(Some(LogEntry {
                // a time before 1970 or without a number becomes zero
                time_usec: (seconds * 1e6) as u64,
                entry: Kept::new(entry),
            }))
        })
    }
}

/// An entry of the framework.
pub struct LogEntry {
    time_usec: u64,
    entry: Kept<OSLogEntry>,
}

/// Writes the text that a property of an object has, if any.
macro_rules! read_text {
    ($object:expr, $property:ident, $to:expr) => {{
        // SAFETY: the property exists for objects of this class. It is a string or nil.
        let text: Option<Retained<NSString>> = unsafe { msg_send![$object, $property] };
        copy_text(text.as_deref(), $to);
    }};
}

impl Record for LogEntry {
    fn time_usec(&self) -> u64 {
        self.time_usec
    }

    fn describe(&self, with_texts: bool, to: &mut Entry) -> Result<(), String> {
        guarded(|| {
            let entry = &*self.entry;
            to.message.clear();
            to.format.clear();
            if with_texts {
                read_text!(entry, composedMessage, &mut to.message);
            }
            // SAFETY: the getters here have no arguments, and are called on objects of their class. They give numbers.
            to.store_category = unsafe { entry.storeCategory() }.0;
            if let Some(log) = entry.downcast_ref::<OSLogEntryLog>() {
                to.kind = Kind::Log;
                // SAFETY: as above.
                to.level = unsafe { log.level() }.0;
                describe_process(log, to);
                describe_payload(log, with_texts, to);
            } else if let Some(activity) = entry.downcast_ref::<OSLogEntryActivity>() {
                to.kind = Kind::Activity;
                // SAFETY: as above.
                to.parent_activity = unsafe { activity.parentActivityIdentifier() };
                describe_process(activity, to);
            } else if let Some(signpost) = entry.downcast_ref::<OSLogEntrySignpost>() {
                to.kind = Kind::Signpost;
                // SAFETY: as above.
                to.signpost = unsafe { signpost.signpostIdentifier() };
                // SAFETY: as above.
                to.signpost_type = unsafe { signpost.signpostType() }.0;
                read_text!(signpost, signpostName, &mut to.signpost_name);
                describe_process(signpost, to);
                describe_payload(signpost, with_texts, to);
            } else if entry.downcast_ref::<OSLogEntryBoundary>().is_some() {
                to.kind = Kind::Boundary;
            } else {
                to.kind = Kind::Other;
            }
            Ok(())
        })
    }
}

fn describe_process<E: OSLogEntryFromProcess + Message>(entry: &E, to: &mut Entry) {
    read_text!(entry, process, &mut to.process);
    read_text!(entry, sender, &mut to.sender);
    // SAFETY: the class has the protocol with these getters, which give numbers.
    unsafe {
        to.pid = entry.processIdentifier();
        to.thread = entry.threadIdentifier();
        to.activity = entry.activityIdentifier();
    }
}

fn describe_payload<E: OSLogEntryWithPayload + Message>(
    entry: &E,
    with_texts: bool,
    to: &mut Entry,
) {
    read_text!(entry, subsystem, &mut to.subsystem);
    read_text!(entry, category, &mut to.category);
    if with_texts {
        read_text!(entry, formatString, &mut to.format);
    }
    // SAFETY: the class has the protocol with this getter, which gives an array or nil.
    let components: Option<Retained<NSArray>> = unsafe { msg_send![entry, components] };
    to.components = components.map_or(0, |components| components.len());
}

/// Any program writes what it wants into the log, also text that is not valid Unicode. `NSString` of `objc2` is not made for
/// that.
fn copy_text(text: Option<&NSString>, to: &mut String) {
    to.clear();
    let Some(text) = text else { return };
    // SAFETY: the method gives a C string, or null for what cannot be UTF-8.
    let bytes: *const c_char = unsafe { msg_send![text, UTF8String] };
    if bytes.is_null() {
        let units: Vec<u16> = (0..text.length())
            .map(|index| text.characterAtIndex(index))
            .collect();
        to.push_str(&String::from_utf16_lossy(&units));
        return;
    }
    // SAFETY: it ends with a zero, and lives as long as the text and the pool of `guarded`, which is the innermost.
    let bytes = unsafe { CStr::from_ptr(bytes) };
    to.push_str(&bytes.to_string_lossy());
}

#[cfg(test)]
mod tests;
