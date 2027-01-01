// SPDX-License-Identifier: GPL-3.0-or-later
//! What is asked of the unified log.

use logs_query::Direction;

use crate::{predicate::Condition, steps::Span};

/// The unified log of a system.
pub trait LogStore: Send + Sync + 'static {
    type Snapshot: Snapshot;

    /// Opens the log as it is now: what is written later is not in the snapshot.
    fn open(&self) -> Result<Self::Snapshot, String>;

    /// Few more readings are possible in this process: no new query shall begin.
    fn is_worn_out(&self) -> bool {
        false
    }
}

pub trait Snapshot {
    type Record: Record;
    type Reader: Reader<Record = Self::Record>;

    /// Whether another reading is possible. Without this check it could hang.
    fn check(&self) -> Result<(), String> {
        Ok(())
    }

    /// Starts to read. It fails when the store does not know one of the conditions.
    fn read(&self, order: &Order<'_>) -> Result<Self::Reader, String>;
}

/// What to read.
///
/// The store keeps less of it than one expects:
/// - Forward, the entries begin where the span does. Backward they always begin with the newest of all, which can be long
///   after the span.
/// - It does not stop at the end of the span. With conditions it looks for the next entry that meets them, however far, and
///   nothing can interrupt that. So the first entry beyond the end comes whether it meets the conditions or not.
#[derive(Clone, Copy, Debug)]
pub struct Order<'a> {
    pub span: Span,
    pub direction: Direction,
    /// An entry must meet all of them.
    pub conditions: &'a [Condition],
}

/// The entries, one after the other.
pub trait Reader {
    type Record;

    fn next(&mut self) -> Result<Option<Self::Record>, String>;
}

/// An entry of the log. It can be kept after the reader went on.
pub trait Record {
    /// Microseconds since 1970. Zero when it has no time.
    fn time_usec(&self) -> u64;

    /// Writes its values over those of `entry`. Its texts cost more than all the others together.
    fn describe(&self, with_texts: bool, entry: &mut Entry) -> Result<(), String>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    Log,
    Activity,
    Signpost,
    Boundary,
    #[default]
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Log => "Log",
            Self::Activity => "Activity",
            Self::Signpost => "Signpost",
            Self::Boundary => "Boundary",
            Self::Other => "Entry",
        }
    }
}

/// The values of an entry. Those that its kind does not have are not looked at; empty texts are no values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub store_category: isize,

    /// Of a log, an activity and a signpost.
    pub process: String,
    pub pid: i32,
    /// The library that wrote it.
    pub sender: String,
    pub thread: u64,
    pub activity: u64,

    /// Of a log and a signpost.
    pub subsystem: String,
    pub category: String,
    pub components: usize,

    /// Of a log.
    pub level: isize,
    /// Of an activity.
    pub parent_activity: u64,
    /// Of a signpost.
    pub signpost: u64,
    pub signpost_name: String,
    pub signpost_type: isize,

    /// The texts, when they were asked for.
    pub message: String,
    pub format: String,
}
