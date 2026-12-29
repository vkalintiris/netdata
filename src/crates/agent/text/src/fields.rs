// SPDX-License-Identifier: GPL-3.0-or-later
//! Columns and envelope of the table responses of Functions (`buffer_rrdf_table_*`).

use crate::json::JsonWriter;

macro_rules! named {
    ($(#[$doc:meta])* $name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
        pub enum $name {
            #[default]
            $($variant),+
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }
    };
}

named!(FieldType {
    None = "none",
    Integer = "integer",
    Boolean = "boolean",
    String = "string",
    DetailString = "detail-string",
    BarWithInteger = "bar-with-integer",
    Duration = "duration",
    Timestamp = "timestamp",
    Array = "array",
    Float = "float",
});

impl FieldType {
    /// The plain JSON type of the values (`field_type_to_json_scalar_type()`).
    pub const fn json_scalar_type(self) -> &'static str {
        match self {
            Self::Integer
            | Self::Float
            | Self::BarWithInteger
            | Self::Duration
            | Self::Timestamp => "number",
            Self::Boolean => "boolean",
            Self::String | Self::DetailString => "string",
            Self::Array => "array",
            Self::None => "unknown",
        }
    }
}

named!(FieldVisual {
    Value = "value",
    Bar = "bar",
    Pill = "pill",
    Rich = "richValue",
    RowOptions = "rowOptions",
});

named!(FieldTransform {
    None = "none",
    Number = "number",
    DurationSeconds = "duration",
    DatetimeMs = "datetime",
    DatetimeUsec = "datetime_usec",
    Xml = "xml",
    Sql = "sql",
});

named!(FieldSummary {
    UniqueCount = "uniqueCount",
    Sum = "sum",
    Min = "min",
    Max = "max",
    Mean = "mean",
    Median = "median",
    Count = "count",
});

named!(FieldFilter { None = "none", Range = "range", Multiselect = "multiselect", Facet = "facet" });

/// `RRDF_FIELD_SORT`. A fixed descending column is written as `ascending`, because C looks the name up by the
/// whole value.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FieldSort {
    pub descending: bool,
    /// The user may not change the order.
    pub fixed: bool,
}

/// `RRDF_FIELD_OPTIONS`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FieldOptions {
    pub unique_key: bool,
    pub visible: bool,
    pub sticky: bool,
    pub full_width: bool,
    pub wrap: bool,
    /// Not a presentable column.
    pub dummy: bool,
    pub expanded_filter: bool,
}

/// One column of a table.
#[derive(Clone, Copy, Debug, Default)]
pub struct Field<'a> {
    pub key: &'a str,
    pub name: &'a str,
    pub kind: FieldType,
    pub visual: FieldVisual,
    pub transform: FieldTransform,
    pub decimal_points: usize,
    pub units: Option<&'a str>,
    /// The value that fills a bar; `None` (or NaN) writes no `max`.
    pub max: Option<f64>,
    pub sort: FieldSort,
    pub pointer_to: Option<&'a str>,
    pub summary: FieldSummary,
    pub filter: FieldFilter,
    pub options: FieldOptions,
    pub default_value: Option<&'a str>,
}

/// `buffer_rrdf_table_add_field()`.
pub fn add_field(wb: &mut JsonWriter, index: usize, field: &Field<'_>) {
    let o = field.options;
    wb.member_add_object(field.key);

    wb.member_add_uint64("index", index as u64);
    wb.member_add_boolean("unique_key", o.unique_key);
    wb.member_add_string("name", field.name);
    wb.member_add_boolean("visible", o.visible);
    wb.member_add_string("type", field.kind.as_str());
    wb.member_add_string_or_omit("units", field.units);
    wb.member_add_string("visualization", field.visual.as_str());

    wb.member_add_object("value_options");
    wb.member_add_string_or_omit("units", field.units);
    wb.member_add_string("transform", field.transform.as_str());
    wb.member_add_uint64("decimal_points", field.decimal_points as u64);
    wb.member_add_string_opt("default_value", field.default_value);
    wb.object_close();

    if let Some(max) = field.max.filter(|m| !m.is_nan()) {
        wb.member_add_double("max", max);
    }

    wb.member_add_string_or_omit("pointer_to", field.pointer_to);
    wb.member_add_string(
        "sort",
        if field.sort.descending && !field.sort.fixed {
            "descending"
        } else {
            "ascending"
        },
    );
    wb.member_add_boolean("sortable", !field.sort.fixed);
    wb.member_add_boolean("sticky", o.sticky);
    wb.member_add_string("summary", field.summary.as_str());
    wb.member_add_string("filter", field.filter.as_str());

    wb.member_add_boolean("full_width", o.full_width);
    wb.member_add_boolean("wrap", o.wrap);
    wb.member_add_boolean("default_expanded_filter", o.expanded_filter);
    if o.dummy {
        wb.member_add_boolean("dummy", true);
    }

    wb.object_close();
}

/// The head of a table response; the columns and the rows follow.
pub fn table_begin(wb: &mut JsonWriter, hostname: Option<&str>, update_every: i64, help: &str) {
    if let Some(hostname) = hostname {
        wb.member_add_string("hostname", hostname);
    }
    wb.member_add_uint64("status", 200);
    wb.member_add_string("type", "table");
    wb.member_add_time_t("update_every", update_every);
    wb.member_add_boolean("has_history", false);
    wb.member_add_string("help", help);
}

/// Adds `expires` as the last member and closes the response.
pub fn finalize_with_expiry(mut wb: JsonWriter, expires: i64) -> Vec<u8> {
    wb.member_add_time_t("expires", expires);
    wb.finalize()
}
