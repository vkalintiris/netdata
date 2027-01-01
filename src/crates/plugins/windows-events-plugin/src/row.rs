// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns an event into the values of a row.

use std::{
    fmt::{Display, Write},
    sync::Arc,
};

use logs_query::FieldId;

use crate::{
    accounts::User,
    columns::Column,
    event_log::{Event, Guid},
};

/// The names for what an event has as numbers.
pub struct RowNames<'a> {
    /// For an event that does not say where it is.
    pub channel: &'a str,
    pub api: &'static str,
    pub level: Arc<str>,
    pub task: Arc<str>,
    pub opcode: Arc<str>,
    pub keywords: Arc<str>,
    pub user: Option<Arc<User>>,
    /// Empty when nobody searches.
    pub texts: String,
}

/// The values of one row, in one piece of memory that the next row uses again.
#[derive(Default)]
pub struct Row {
    text: String,
    /// Where the value of each column ends.
    ends: Vec<(Column, usize)>,
}

impl Row {
    /// Takes the values of an event. Those that say nothing are left out.
    pub fn fill(&mut self, event: &Event, names: &RowNames<'_>) {
        self.text.clear();
        self.ends.clear();
        let channel = match event.channel.as_str() {
            "" => names.channel,
            channel => channel,
        };
        self.text(Column::Computer, &event.computer);
        self.text(Column::Channel, channel);
        self.text(Column::Provider, &event.provider);
        if let Some(user) = &names.user {
            self.text(Column::UserAccount, &user.name);
            self.text(Column::UserDomain, &user.domain);
            self.text(Column::UserSid, &user.sid);
        }
        self.add(Column::EventId, event.id);
        self.text(Column::EventsApi, names.api);
        self.text(Column::Level, &names.level);
        self.add(Column::LevelId, event.level);
        self.number(Column::ProcessId, event.process);
        self.number(Column::ThreadId, event.thread);
        self.text(Column::Task, &names.task);
        self.add(Column::TaskId, event.task);
        self.text(Column::Opcode, &names.opcode);
        self.add(Column::OpcodeId, event.opcode);
        self.text(Column::Keywords, &names.keywords);
        self.add(
            Column::KeywordsId,
            format_args!("0x{:016X}", event.keywords),
        );
        self.guid(Column::ProviderGuid, event.provider_id);
        self.guid(Column::ActivityId, event.activity);
        self.guid(Column::RelatedActivityId, event.related_activity);
        if event.qualifiers != 0 {
            self.add(Column::Qualifiers, format_args!("0x{:X}", event.qualifiers));
        }
        self.add(Column::EventRecordId, event.record);
        self.number(Column::Version, event.version.into());
        self.text(Column::Texts, &names.texts);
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

    fn number(&mut self, column: Column, value: u32) {
        if value != 0 {
            self.add(column, value);
        }
    }

    fn guid(&mut self, column: Column, value: Option<Guid>) {
        if let Some(value) = value {
            self.add(column, value);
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

    fn shown(event: &Event, user: Option<User>, texts: &str) -> Vec<String> {
        let names = RowNames {
            channel: "System",
            api: "Windows Event Log",
            level: "Error".into(),
            task: "None".into(),
            opcode: "Info".into(),
            keywords: "Event Log Classic".into(),
            user: user.map(Arc::new),
            texts: texts.into(),
        };
        let mut row = Row::default();
        // a second event leaves nothing of the first
        row.fill(
            &Event {
                computer: "other".into(),
                ..Event::default()
            },
            &names,
        );
        row.fill(event, &names);
        let show = |(FieldId(field), value): (FieldId, &[u8])| {
            format!("{}={}", FIELDS[field].name, str::from_utf8(value).unwrap())
        };
        row.values().into_iter().map(show).collect()
    }

    #[test]
    fn a_full_event_has_all_columns() {
        let event = Event {
            time_usec: 1,
            channel: "Application".into(),
            computer: "host".into(),
            provider: "Test".into(),
            provider_id: Some(Guid(
                0x96c5_ca72,
                0x9bd8,
                0x4634,
                [0x81, 0xe5, 0, 0, 0x14, 0xe7, 0xda, 0x7a],
            )),
            user: vec![1],
            record: 77,
            id: 1000,
            qualifiers: 0xc000,
            version: 2,
            level: 2,
            task: 3,
            opcode: 4,
            keywords: 0x80_0000_0000_0000,
            process: 5,
            thread: 6,
            activity: Some(Guid(1, 2, 3, [4; 8])),
            related_activity: Some(Guid(5, 6, 7, [8; 8])),
        };
        let user = User {
            sid: "S-1-5-18".into(),
            domain: "NT AUTHORITY".into(),
            name: "SYSTEM".into(),
        };
        assert_eq!(
            shown(&event, Some(user), "the message"),
            [
                "Computer=host",
                "Channel=Application",
                "Provider=Test",
                "UserAccount=SYSTEM",
                "UserDomain=NT AUTHORITY",
                "UserSID=S-1-5-18",
                "EventID=1000",
                "EventsAPI=Windows Event Log",
                "Level=Error",
                "LevelID=2",
                "ProcessID=5",
                "ThreadID=6",
                "Task=None",
                "TaskID=3",
                "Opcode=Info",
                "OpcodeID=4",
                "Keywords=Event Log Classic",
                "KeywordsID=0x0080000000000000",
                "ProviderGUID=96c5ca72-9bd8-4634-81e5-000014e7da7a",
                "ActivityID=00000001-0002-0003-0404-040404040404",
                "RelatedActivityID=00000005-0006-0007-0808-080808080808",
                "Qualifiers=0xC000",
                "EventRecordID=77",
                "Version=2",
                "Texts=the message",
            ]
        );
    }

    #[test]
    fn what_says_nothing_is_left_out() {
        assert_eq!(
            shown(&Event::default(), None, ""),
            [
                "Channel=System",
                "EventID=0",
                "EventsAPI=Windows Event Log",
                "Level=Error",
                "LevelID=0",
                "Task=None",
                "TaskID=0",
                "Opcode=Info",
                "OpcodeID=0",
                "Keywords=Event Log Classic",
                "KeywordsID=0x0000000000000000",
                "EventRecordID=0",
            ]
        );
    }
}
