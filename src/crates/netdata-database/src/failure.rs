// SPDX-License-Identifier: GPL-3.0-or-later
//! Why something with a database did not work.
use rusqlite::{Error, ErrorCode};

/// What the caller can do about it. The Agent's log has the rest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// There is no such file.
    Missing,
    /// It could not be opened, or the Agent ends.
    Closed,
    /// It could not be opened yet, and is tried again.
    NotOpenYet,
    /// A part of the content is broken, and no repetition helps.
    Damaged,
    /// The file has something else, so nothing in it can be read.
    NotADatabase,
    /// It may work later, for example when the disk has space again.
    Failed,
}

impl Failure {
    /// Whether the file has to be repaired or replaced.
    pub fn is_of_the_file(self) -> bool {
        matches!(self, Self::Damaged | Self::NotADatabase)
    }
}

impl From<&Error> for Failure {
    fn from(error: &Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt) => Self::Damaged,
            Some(ErrorCode::NotADatabase) => Self::NotADatabase,
            Some(ErrorCode::OperationInterrupted) => Self::Closed,
            _ => Self::Failed,
        }
    }
}
