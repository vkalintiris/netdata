// SPDX-License-Identifier: GPL-3.0-or-later
//! Entries logged the way Netdata logs, for its shell scripts: only the fields of Netdata, filtered by its log
//! level, in the format and to the destination that its environment names.
//!
//! [`fields`] is the list of fields, [`format`] writes them, [`output`] delivers, [`flood`] limits.
//!
//! The logger of the daemon (`nd-log`) knows the same fields and formats, but takes fields by name only for the
//! event log of Windows.

mod fields;
mod flood;
mod format;
#[cfg_attr(windows, path = "event_log.rs")]
mod output;

use fields::{Field, Priority};

use crate::input::{Lines, Next};
use crate::{complain, entry};

/// One entry: at most one value for each field.
#[derive(Default)]
struct Record {
    values: Vec<(Field, Vec<u8>)>,
}

impl Record {
    fn set(&mut self, field: Field, value: Vec<u8>) {
        match self.values.iter_mut().find(|(f, _)| *f == field) {
            Some((_, old)) => *old = value,
            None => self.values.push((field, value)),
        }
    }

    fn get(&self, field: Field) -> Option<&[u8]> {
        let found = self.values.iter().find(|(f, _)| *f == field)?;
        Some(found.1.as_slice())
    }

    fn set_default(&mut self, field: Field, value: impl FnOnce() -> Vec<u8>) {
        if self.get(field).is_none() {
            self.set(field, value());
        }
    }
}

/// What the environment of Netdata says about logging.
struct Logger {
    level: Priority,
    flood: flood::Limit,
    invocation_id: String,
    output: output::Output,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl Logger {
    fn from_environment() -> Self {
        let invocation_id = var("NETDATA_INVOCATION_ID")
            .or_else(|| var("INVOCATION_ID"))
            .and_then(nd_text::uuid::parse)
            .map_or_else(
                || uuid::Uuid::new_v4().simple().to_string(),
                |id| nd_text::uuid::unparse_lower_compact(&id),
            );
        Self {
            level: var("NETDATA_LOG_LEVEL")
                .map_or(Priority::Info, |level| Priority::parse(level.as_bytes())),
            flood: flood::Limit::from_environment(var),
            invocation_id,
            output: output::Output::from_environment(),
        }
    }

    /// Adds what every line has and writes it, unless its priority or the flood protection say otherwise.
    fn log(&mut self, record: Record) {
        let priority = record
            .get(Field::PRIORITY)
            .map_or(Priority::Info, Priority::parse);
        if priority > self.level {
            return;
        }
        // notifications of alerts are not limited: each one matters
        let limited = record.get(Field::SOURCE) != Some(b"health".as_slice());
        if limited {
            match self.flood.check(std::time::Instant::now()) {
                flood::Verdict::Pass => {}
                flood::Verdict::Drop => return,
                flood::Verdict::Announce(notice) => {
                    let mut record = Record::default();
                    record.set(Field::MESSAGE, notice.into_bytes());
                    record.set(Field::MESSAGE_ID, fields::FLOOD_MESSAGE_ID.into());
                    self.write(record, priority);
                    return;
                }
            }
        }
        self.write(record, priority);
    }

    fn write(&self, mut record: Record, priority: Priority) {
        record.set(Field::PRIORITY, priority.number().to_string().into_bytes());
        record.set_default(Field::SOURCE, || b"collector".to_vec());
        record.set_default(Field::IDENTIFIER, || b"systemd-cat-native".to_vec());
        record.set_default(Field::INVOCATION_ID, || self.invocation_id.clone().into());
        record.set_default(Field::TID, || std::process::id().to_string().into_bytes());
        self.output.write(&record, priority);
    }
}

/// True when at least one entry was read.
pub(crate) fn run(input: &mut Lines, newline: &[u8]) -> bool {
    let mut logger = Logger::from_environment();
    let mut record = Record::default();
    let mut entries = 0u64;
    loop {
        let (line, ended): (&[u8], bool) = match input.next(None) {
            Ok(Next::Line(line)) => (line, false),
            Ok(Next::Idle) => continue,
            Ok(Next::End) => (b"", true),
            Err(e) => {
                complain!("Cannot read the input: {e}");
                return false;
            }
        };
        if !line.is_empty() {
            add_line(&mut logger, &mut record, line, newline);
            continue;
        }
        if !record.values.is_empty() {
            let mut complete = std::mem::take(&mut record);
            let count = complete.values.len();
            complete.set_default(Field::MESSAGE, || {
                format!("added {count} fields").into_bytes()
            });
            logger.log(complete);
            entries += 1;
        }
        if ended {
            return entries > 0;
        }
    }
}

fn add_line(logger: &mut Logger, record: &mut Record, line: &[u8], newline: &[u8]) {
    // no field has such a name, and it is not repeated in the log
    let unprintable = |name: &[u8]| name.is_empty() || name.iter().any(u8::is_ascii_control);
    let complaint = match entry::split_field(line) {
        Some((name, _)) if unprintable(name) => {
            // tells the user, once
            entry::usable_name(name);
            return;
        }
        Some((name, value)) => match Field::by_journal_name(name) {
            Some(field) => {
                record.set(field, entry::with_newlines(value, newline).into_owned());
                return;
            }
            None => format!(
                "Field '{}' is not a Netdata field. Ignoring it.",
                String::from_utf8_lossy(name)
            ),
        },
        None => format!(
            "Line does not contain an = sign; ignoring it: {}",
            String::from_utf8_lossy(line)
        ),
    };
    let mut about = Record {
        values: record.values.clone(),
    };
    about.set(Field::PRIORITY, b"3".to_vec());
    about.set(Field::MESSAGE, complaint.into_bytes());
    logger.log(about);
}
