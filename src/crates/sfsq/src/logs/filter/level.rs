//! The derived key `level`: one of six ordered levels made from a record's
//! `severity_number` (1 to 24, the OpenTelemetry ranges) or, failing that,
//! its `severity_text` by a fixed table. The index path classifies each
//! distinct stored value with these functions and the row path each row's
//! values, so both read the same level from the same record.

/// A recognised level, in its order: [`Level::Trace`] is the lowest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Level {
    pub const ALL: [Level; 6] = [
        Level::Trace,
        Level::Debug,
        Level::Info,
        Level::Warn,
        Level::Error,
        Level::Fatal,
    ];

    /// The name a query and an answer use.
    pub fn name(self) -> &'static str {
        match self {
            Level::Trace => "trace",
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
            Level::Fatal => "fatal",
        }
    }

    /// The level named `name` exactly (lower case), if any.
    pub fn from_name(name: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|level| level.name() == name)
    }

    pub(super) fn index(self) -> usize {
        self as usize
    }
}

/// The level of a stored `severity_number` value: 1-4 trace, 5-8 debug,
/// 9-12 info, 13-16 warn, 17-20 error, 21-24 fatal; `None` for any other
/// number and for a value that is not an integer.
pub fn level_of_number(value: &str) -> Option<Level> {
    let number: i64 = value.parse().ok()?;
    let level = match number {
        1..=4 => Level::Trace,
        5..=8 => Level::Debug,
        9..=12 => Level::Info,
        13..=16 => Level::Warn,
        17..=20 => Level::Error,
        21..=24 => Level::Fatal,
        _ => return None,
    };
    Some(level)
}

/// The level of a stored `severity_text` value by the fixed table, compared
/// without ASCII case; `None` for a word not in it.
pub fn level_of_text(value: &str) -> Option<Level> {
    let level = match value.to_ascii_lowercase().as_str() {
        "trace" | "verbose" => Level::Trace,
        "dbg" | "debug" => Level::Debug,
        "notice" | "info" | "information" | "informational" => Level::Info,
        "warn" | "warning" => Level::Warn,
        "err" | "error" => Level::Error,
        "crit" | "critical" | "alert" | "emerg" | "fatal" | "panic" => Level::Fatal,
        _ => return None,
    };
    Some(level)
}

/// A set of the values of `level`: the six levels, `unknown` (a severity was
/// sent but is not recognised) and null (no severity at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct LevelSet(u8);

impl LevelSet {
    const UNKNOWN: u8 = 1 << 6;
    const NULL: u8 = 1 << 7;

    pub(super) fn insert_level(&mut self, level: Level) {
        self.0 |= 1 << level.index();
    }

    pub(super) fn insert_unknown(&mut self) {
        self.0 |= Self::UNKNOWN;
    }

    pub(super) fn insert_null(&mut self) {
        self.0 |= Self::NULL;
    }

    pub(super) fn has_level(self, level: Level) -> bool {
        self.0 & (1 << level.index()) != 0
    }

    pub(super) fn has_unknown(self) -> bool {
        self.0 & Self::UNKNOWN != 0
    }

    pub(super) fn has_null(self) -> bool {
        self.0 & Self::NULL != 0
    }
}
