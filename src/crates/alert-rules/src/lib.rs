// SPDX-License-Identifier: GPL-3.0-or-later
//! Alerts as rules of Prometheus, with the additions of Netdata: levels beside the query, a value at which a level ends, and
//! an answer to missing data.
//!
//! [`file::parse`] reads a rule file. An [`engine::Engine`] keeps the alerts of the rules: it is given a time and the data,
//! and says what changed. It reads no clock and no files, so all that it does can be repeated.

pub mod duration;
pub mod engine;
pub mod file;
pub mod query;
#[cfg(any(test, feature = "fixtures"))]
pub mod replay;
pub mod settings;
pub mod template;
mod yaml;

/// A place in a file. The first character is at line 1 and column 1.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Position {
    pub line: usize,
    pub column: usize,
}

/// What is wrong in a file, and where.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Problem {
    pub position: Position,
    pub message: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Position { line, column } = self.position;
        write!(out, "{line}:{column}: {}", self.message)
    }
}

impl std::error::Error for Problem {}
