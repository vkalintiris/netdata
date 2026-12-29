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
    /// The content is broken, and no repetition helps.
    Damaged,
    /// It may work later, for example when the disk has space again.
    Failed,
}

impl From<&Error> for Failure {
    fn from(error: &Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Damaged,
            _ => Self::Failed,
        }
    }
}
