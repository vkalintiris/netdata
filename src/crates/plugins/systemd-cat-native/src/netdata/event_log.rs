// SPDX-License-Identifier: GPL-3.0-or-later
//! The destination that the environment of Netdata names, on Windows: the event log, else stderr. `output.rs` is
//! that of Unix.

use std::io::{IsTerminal as _, Write as _};

use nd_text::console::ConsoleSafe;

use super::Record;
use super::fields::Priority;
use super::format;
use crate::complain;

#[derive(Clone, Copy)]
pub(super) enum Format {
    Logfmt,
    Json,
}

pub(super) enum Output {
    EventLog(nd_log::EventLog, Format),
    Stderr(Format),
}

impl Output {
    pub(super) fn from_environment() -> Self {
        let format = match super::var("NETDATA_LOG_FORMAT").as_deref() {
            Some("json") => Format::Json,
            _ => Format::Logfmt,
        };
        // without a method it is the event log, as with C
        if super::var("NETDATA_LOG_METHOD").as_deref() == Some("stderr") {
            return Self::Stderr(format);
        }
        match nd_log::EventLog::open() {
            Ok(log) => Self::EventLog(log, format),
            Err(e) => {
                complain!("Cannot open the event log of Windows: {e}. Using stderr.");
                Self::Stderr(format)
            }
        }
    }

    /// Writes the record. What the event log does not take goes to stderr.
    pub(super) fn write(&self, record: &Record, _priority: Priority) {
        let format = match self {
            Self::EventLog(log, format) => {
                let fields: Vec<_> = record
                    .values
                    .iter()
                    .filter(|(_, value)| !value.is_empty())
                    .map(|(field, value)| (field.journal_name(), String::from_utf8_lossy(value)))
                    .collect();
                let fields = fields.iter().map(|(name, value)| (*name, value.as_ref()));
                if log.write(fields).is_ok() {
                    return;
                }
                *format
            }
            Self::Stderr(format) => *format,
        };
        let mut line = match format {
            Format::Logfmt => format::logfmt(record),
            Format::Json => format::json(record),
        };
        line.push(b'\n');
        // one write, so that lines of concurrent scripts do not mix
        let stderr = std::io::stderr();
        let is_console = stderr.is_terminal();
        let _ = ConsoleSafe::new(stderr, is_console).write_all(&line);
    }
}
