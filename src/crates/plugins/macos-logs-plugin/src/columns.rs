// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of the table, and how they look.

use logs_query::{
    ColumnStyle, Field, FieldId, FieldRole, Fields, OptionOrder, Presentation, last_value,
};
use serde_json::{Value, json};

/// A variant's place here is the place of its entry in [`FIELDS`]: nothing else ties the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Message,
    Level,
    /// The number of the level. It is only searched.
    LevelId,
    Process,
    Pid,
    Sender,
    Subsystem,
    Category,
    EntryType,
    StoreCategory,
    ThreadId,
    ActivityId,
    ParentActivityId,
    FormatString,
    ComponentCount,
    SignpostId,
    SignpostName,
    SignpostType,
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
    field("MESSAGE", FieldRole::LateColumn),
    field("LEVEL", FieldRole::Column),
    field("LEVEL_ID", FieldRole::SearchOnly),
    field("PROCESS", FieldRole::Column),
    field("PID", FieldRole::Column),
    field("SENDER", FieldRole::Column),
    field("SUBSYSTEM", FieldRole::Column),
    field("CATEGORY", FieldRole::Column),
    field("ENTRY_TYPE", FieldRole::Column),
    field("STORE_CATEGORY", FieldRole::Column),
    field("THREAD_ID", FieldRole::Column),
    field("ACTIVITY_ID", FieldRole::Column),
    field("PARENT_ACTIVITY_ID", FieldRole::Column),
    field("FORMAT_STRING", FieldRole::LateColumn),
    field("COMPONENT_COUNT", FieldRole::Column),
    field("SIGNPOST_ID", FieldRole::Column),
    field("SIGNPOST_NAME", FieldRole::Column),
    field("SIGNPOST_TYPE", FieldRole::Column),
];

const fn field(name: &'static str, role: FieldRole) -> Field {
    Field { name, role }
}

/// The fields that users can filter by, and see in a histogram.
pub const FACETS: &[Column] = &[
    Column::Level,
    Column::Process,
    Column::Sender,
    Column::Subsystem,
    Column::Category,
    Column::EntryType,
    Column::StoreCategory,
    Column::ComponentCount,
    Column::SignpostName,
    Column::SignpostType,
];

const VISIBLE: &[Column] = &[
    Column::Message,
    Column::Level,
    Column::Process,
    Column::Sender,
    Column::Subsystem,
    Column::Category,
];

/// How the table looks. All values are texts already.
pub struct Look {
    /// The request has `slice` on, which is the default.
    pub is_sliced: bool,
}

impl Presentation for Look {
    fn column(&self, field: &str) -> ColumnStyle {
        let is = |column: &Column| column.name() == field;
        ColumnStyle {
            visible: VISIBLE.iter().any(is),
            is_facet: FACETS.iter().any(is),
            full_width: is(&Column::Message),
            expanded_filter: is(&Column::Level),
            is_xml: false,
        }
    }

    // As the C plugin, which lists the values of a facet by name when `slice` is on, without one for the rows that have no
    // value, and else by their number of rows, with it.
    fn option_order(&self, _: &str) -> OptionOrder {
        if self.is_sliced {
            OptionOrder::Value
        } else {
            OptionOrder::Count
        }
    }

    fn lists_unset(&self) -> bool {
        !self.is_sliced
    }

    fn row_options(&self, fields: &Fields) -> Value {
        let severity = match last_value(fields, Column::Level.name()) {
            Some(b"Debug") => "debug",
            Some(b"Notice") => "notice",
            Some(b"Error" | b"Fault") => "critical",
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
            (Column::Message, "MESSAGE"),
            (Column::LevelId, "LEVEL_ID"),
            (Column::Sender, "SENDER"),
            (Column::StoreCategory, "STORE_CATEGORY"),
            (Column::ParentActivityId, "PARENT_ACTIVITY_ID"),
            (Column::SignpostType, "SIGNPOST_TYPE"),
        ] {
            assert_eq!(column.name(), name);
        }
        assert_eq!(FIELDS.len(), Column::SignpostType as usize + 1);
    }
}
