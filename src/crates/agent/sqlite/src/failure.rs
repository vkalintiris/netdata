// SPDX-License-Identifier: GPL-3.0-or-later
//! Why opening a database failed, for the fatal message and the status file. No SQL text and no paths.

use crate::system;
use rusqlite::ffi;
use std::fmt;

/// What a corruption error did for the next start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Recovery {
    /// Not a corruption error.
    #[default]
    None,
    /// The `.recover` (corrupt) or `.delete` (not a database) marker was created.
    Requested,
    /// A corruption error, but no marker could be created.
    NotMarked,
}

/// The first statement of an initialization that failed (`SQLITE_INIT_FAILURE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InitFailure {
    /// `meta_open`, `meta_config`, `meta_init`, `meta_cleanup`, `context_open`, `context_config`, `context`,
    /// `context_init`, `context_cleanup`, `ml_open`, `ml_config`, `ml_models`.
    pub stage: &'static str,
    /// The `PRAGMA` name, or the index of the statement in its batch. Empty when opening failed.
    pub statement: String,
    /// The primary result code.
    pub code: i32,
    /// The extended result code.
    pub(crate) extended_code: i32,
    /// The OS error, known only for `SQLITE_CANTOPEN` and `SQLITE_IOERR`; 0 otherwise.
    pub os_errno: i32,
    pub recovery: Recovery,
}

impl fmt::Display for InitFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reset = self.code == ffi::SQLITE_NOTADB;
        let recovery = match self.recovery {
            Recovery::None => "",
            Recovery::Requested if reset => "; reset requested for the next start",
            Recovery::Requested => "; recovery requested for the next start",
            Recovery::NotMarked if reset => "; reset could not be requested",
            Recovery::NotMarked => "; recovery could not be requested",
        };
        let space = if self.statement.is_empty() { "" } else { " " };
        write!(
            f,
            "{}{space}{} failed: SQLite rc {}, extended {} ({}), {} {}{recovery}",
            self.stage,
            self.statement,
            self.code,
            self.extended_code,
            ffi::code_to_str(self.extended_code),
            system::OS_ERROR,
            self.os_errno,
        )
    }
}

impl std::error::Error for InitFailure {}

/// The primary and extended code of an error; `SQLITE_ERROR` for those of `rusqlite` itself.
pub(crate) fn codes(error: &rusqlite::Error) -> (i32, i32) {
    let extended = error
        .sqlite_extended_error_code()
        .unwrap_or(ffi::SQLITE_ERROR);
    (extended & 0xff, extended)
}

/// A statement name that is safe to report (`init_statement_id()`).
pub(crate) fn statement_id(sql: &str, index: usize) -> String {
    const PRAGMA: &str = "PRAGMA ";
    if sql
        .get(..PRAGMA.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(PRAGMA))
    {
        let name: String = sql[PRAGMA.len()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
            .collect();
        // as long as the buffer of C holds
        if !name.is_empty() && name.len() + 8 < 48 {
            return format!("PRAGMA {name}");
        }
    }
    format!("#{index}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The strings follow `init_statement_id()` and `sqlite_init_failure_format()` of sqlite_functions.c.
    #[test]
    fn as_c_names_and_prints_them() {
        assert_eq!(
            statement_id("PRAGMA journal_mode=WAL", 0),
            "PRAGMA journal_mode"
        );
        assert_eq!(
            statement_id("pragma optimize=0x10002", 0),
            "PRAGMA optimize"
        );
        assert_eq!(statement_id("CREATE TABLE x(y)", 3), "#3");
        assert_eq!(statement_id(&format!("PRAGMA {}", "a".repeat(40)), 1), "#1");
        let failure = InitFailure {
            stage: "meta_open",
            statement: String::new(),
            code: 14,
            extended_code: 14,
            os_errno: 2,
            recovery: Recovery::None,
        };
        let text = failure.to_string();
        assert!(
            text.starts_with("meta_open failed: SQLite rc 14, extended 14 ("),
            "{text}"
        );
        let os = format!("), {} 2", system::OS_ERROR);
        assert!(text.ends_with(&os), "{text}");
    }
}
