// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns an entry of the log into the values of a row.

use std::fmt::{Display, Write};

use logs_query::FieldId;

use crate::{
    columns::Column,
    log_store::{Entry, Kind},
};

const UNDEFINED: &str = "Undefined";

pub fn level_name(level: isize) -> &'static str {
    match level {
        1 => "Debug",
        2 => "Info",
        3 => "Notice",
        4 => "Error",
        5 => "Fault",
        _ => UNDEFINED,
    }
}

fn store_category_name(category: isize) -> &'static str {
    match category {
        1 => "Metadata",
        2 => "ShortTerm",
        3 => "LongTermAuto",
        4 => "LongTerm1",
        5 => "LongTerm3",
        6 => "LongTerm7",
        7 => "LongTerm14",
        8 => "LongTerm30",
        _ => UNDEFINED,
    }
}

fn signpost_type_name(signpost_type: isize) -> &'static str {
    match signpost_type {
        1 => "IntervalBegin",
        2 => "IntervalEnd",
        3 => "Event",
        _ => UNDEFINED,
    }
}

/// The values of one row, in one piece of memory that the next row uses again.
#[derive(Default)]
pub struct Row {
    text: String,
    /// Where the value of each column ends.
    ends: Vec<(Column, usize)>,
}

impl Row {
    /// Takes the values of an entry. Those that it does not have are left out.
    pub fn fill(&mut self, entry: &Entry) {
        self.text.clear();
        self.ends.clear();
        let kind = entry.kind;
        let level = if kind == Kind::Log { entry.level } else { 0 };
        self.text(Column::Message, &entry.message);
        self.text(Column::Level, level_name(level));
        self.add(Column::LevelId, level);
        self.text(Column::EntryType, kind.name());
        self.text(
            Column::StoreCategory,
            store_category_name(entry.store_category),
        );
        if matches!(kind, Kind::Log | Kind::Activity | Kind::Signpost) {
            self.text(Column::Process, &entry.process);
            self.text(Column::Sender, &entry.sender);
            self.add(Column::Pid, entry.pid);
            self.add(Column::ThreadId, entry.thread);
            self.add(Column::ActivityId, entry.activity);
        }
        if matches!(kind, Kind::Log | Kind::Signpost) {
            self.text(Column::Subsystem, &entry.subsystem);
            self.text(Column::Category, &entry.category);
            self.add(Column::ComponentCount, entry.components);
            self.text(Column::FormatString, &entry.format);
        }
        if kind == Kind::Activity {
            self.add(Column::ParentActivityId, entry.parent_activity);
        }
        if kind == Kind::Signpost {
            self.add(Column::SignpostId, entry.signpost);
            self.text(Column::SignpostName, &entry.signpost_name);
            self.text(
                Column::SignpostType,
                signpost_type_name(entry.signpost_type),
            );
        }
    }

    fn add(&mut self, column: Column, value: impl Display) {
        // a String takes everything
        let _ = write!(self.text, "{value}");
        self.ends.push((column, self.text.len()));
    }

    fn text(&mut self, column: Column, value: &str) {
        if !value.is_empty() {
            self.text.push_str(value);
            self.ends.push((column, self.text.len()));
        }
    }

    pub fn values(&self) -> Vec<(FieldId, &[u8])> {
        let mut start = 0;
        let values = self.ends.iter().map(|(column, end)| {
            let value = self.text.as_bytes().get(start..*end).unwrap_or_default();
            start = *end;
            (column.id(), value)
        });
        values.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::FIELDS;

    /// An entry that has everything, whatever its kind is.
    fn shown(kind: Kind) -> String {
        let entry = Entry {
            kind,
            store_category: 2,
            process: "launchd".into(),
            pid: 1,
            sender: "libxpc".into(),
            thread: 77,
            activity: 0,
            subsystem: "com.example".into(),
            category: "net".into(),
            components: 3,
            level: 4,
            parent_activity: 5,
            signpost: 6,
            signpost_name: "load".into(),
            signpost_type: 2,
            message: "it failed".into(),
            format: "it %s".into(),
        };
        let mut row = Row::default();
        // a second entry leaves nothing of the first
        row.fill(&Entry {
            process: "other".into(),
            ..entry.clone()
        });
        row.fill(&entry);
        let show = |(FieldId(field), value): (FieldId, &[u8])| {
            format!("{}={}", FIELDS[field].name, str::from_utf8(value).unwrap())
        };
        let values: Vec<String> = row.values().into_iter().map(show).collect();
        values.join(" ")
    }

    #[test]
    fn each_kind_of_entry_has_its_columns() {
        assert_eq!(
            shown(Kind::Log),
            "MESSAGE=it failed LEVEL=Error LEVEL_ID=4 ENTRY_TYPE=Log STORE_CATEGORY=ShortTerm PROCESS=launchd \
             SENDER=libxpc PID=1 THREAD_ID=77 ACTIVITY_ID=0 SUBSYSTEM=com.example CATEGORY=net COMPONENT_COUNT=3 \
             FORMAT_STRING=it %s"
        );
        assert_eq!(
            shown(Kind::Activity),
            "MESSAGE=it failed LEVEL=Undefined LEVEL_ID=0 ENTRY_TYPE=Activity STORE_CATEGORY=ShortTerm PROCESS=launchd \
             SENDER=libxpc PID=1 THREAD_ID=77 ACTIVITY_ID=0 PARENT_ACTIVITY_ID=5"
        );
        assert_eq!(
            shown(Kind::Signpost),
            "MESSAGE=it failed LEVEL=Undefined LEVEL_ID=0 ENTRY_TYPE=Signpost STORE_CATEGORY=ShortTerm PROCESS=launchd \
             SENDER=libxpc PID=1 THREAD_ID=77 ACTIVITY_ID=0 SUBSYSTEM=com.example CATEGORY=net COMPONENT_COUNT=3 \
             FORMAT_STRING=it %s SIGNPOST_ID=6 SIGNPOST_NAME=load SIGNPOST_TYPE=IntervalEnd"
        );
        for (kind, name) in [(Kind::Boundary, "Boundary"), (Kind::Other, "Entry")] {
            assert_eq!(
                shown(kind),
                format!(
                    "MESSAGE=it failed LEVEL=Undefined LEVEL_ID=0 ENTRY_TYPE={name} STORE_CATEGORY=ShortTerm"
                )
            );
        }
    }
}
