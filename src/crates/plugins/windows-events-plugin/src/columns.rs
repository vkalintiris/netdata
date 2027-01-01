// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of the table, and how they look.

use logs_query::{
    ColumnStyle, Field, FieldId, FieldRole, Fields, OptionOrder, Presentation, last_value,
};
use serde_json::{Value, json};

/// The columns in the order in which users see them, then what is only searched.
///
/// A variant's place here is the place of its entry in [`FIELDS`]: nothing else ties the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Computer,
    Channel,
    Provider,
    UserAccount,
    UserDomain,
    UserSid,
    EventId,
    EventsApi,
    Level,
    LevelId,
    ProcessId,
    ThreadId,
    Task,
    TaskId,
    Opcode,
    OpcodeId,
    Keywords,
    KeywordsId,
    Message,
    Xml,
    ProviderGuid,
    ActivityId,
    RelatedActivityId,
    Qualifiers,
    EventRecordId,
    Version,
    /// The message and the data of an event.
    Texts,
}

impl Column {
    pub fn id(self) -> FieldId {
        FieldId(self as usize)
    }

    pub fn name(self) -> &'static str {
        FIELDS.get(self as usize).map_or("", |field| field.name)
    }
}

pub const FIELDS: &[Field] = &[
    column("Computer"),
    column("Channel"),
    column("Provider"),
    column("UserAccount"),
    column("UserDomain"),
    column("UserSID"),
    column("EventID"),
    column("EventsAPI"),
    column("Level"),
    column("LevelID"),
    column("ProcessID"),
    column("ThreadID"),
    column("Task"),
    column("TaskID"),
    column("Opcode"),
    column("OpcodeID"),
    column("Keywords"),
    column("KeywordsID"),
    late("Message"),
    late("XML"),
    column("ProviderGUID"),
    column("ActivityID"),
    column("RelatedActivityID"),
    column("Qualifiers"),
    column("EventRecordID"),
    column("Version"),
    Field {
        name: "Texts",
        role: FieldRole::SearchOnly,
    },
];

/// The fields that users can filter by, and see in a histogram.
pub const FACETS: &[Column] = &[
    Column::Computer,
    Column::Channel,
    Column::Provider,
    Column::UserAccount,
    Column::UserDomain,
    Column::UserSid,
    Column::EventId,
    Column::EventsApi,
    Column::Level,
    Column::Task,
    Column::Opcode,
    Column::Keywords,
];

const VISIBLE: &[Column] = &[
    Column::Computer,
    Column::Provider,
    Column::EventId,
    Column::Task,
    Column::Opcode,
    Column::Message,
];

const fn column(name: &'static str) -> Field {
    Field {
        name,
        role: FieldRole::Column,
    }
}

const fn late(name: &'static str) -> Field {
    Field {
        name,
        role: FieldRole::LateColumn,
    }
}

/// How the table looks. All values are texts already.
pub struct Look;

impl Presentation for Look {
    fn column(&self, field: &str) -> ColumnStyle {
        let is = |column: Column| column.name() == field;
        ColumnStyle {
            visible: VISIBLE.iter().copied().any(is),
            // those that are no filter at first can become one
            is_facet: !is(Column::Message) && !is(Column::Xml),
            full_width: is(Column::Message),
            expanded_filter: is(Column::Level),
            is_xml: is(Column::Xml),
        }
    }

    fn option_order(&self, _: &str) -> OptionOrder {
        OptionOrder::Count
    }

    fn lists_unset(&self) -> bool {
        true
    }

    fn row_options(&self, fields: &Fields) -> Value {
        let severity = match last_value(fields, Column::LevelId.name()) {
            Some(b"1" | b"2") => "critical",
            Some(b"3") => "warning",
            Some(b"5") => "debug",
            _ => "normal",
        };
        json!({ "severity": severity })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_has_its_own_name() {
        for (column, name) in [
            (Column::Computer, "Computer"),
            (Column::UserSid, "UserSID"),
            (Column::KeywordsId, "KeywordsID"),
            (Column::Xml, "XML"),
            (Column::Version, "Version"),
            (Column::Texts, "Texts"),
        ] {
            assert_eq!(column.name(), name);
        }
        assert_eq!(FIELDS.len(), Column::Texts as usize + 1);
    }

    #[test]
    fn rows_have_the_colour_of_their_level() {
        let severity = |level: &str| {
            let fields = Fields::from([("LevelID".into(), vec![level.into()])]);
            Look.row_options(&fields)["severity"].clone()
        };
        let levels = ["0", "1", "2", "3", "4", "5", "16"].map(severity);
        let expected = "normal critical critical warning normal debug normal";
        assert_eq!(levels.to_vec(), expected.split(' ').collect::<Vec<_>>());
    }
}
